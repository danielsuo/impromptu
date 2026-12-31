//! Hermetic tests for `impromptu_postgres_store::backup`: strict env-file
//! loading, URI/TLS/schema resolution, child env scrubbing, secret/userinfo
//! redaction, atomic `0600` archive + manifest writes, failure isolation,
//! exclusive lock contention, and post-verification retention pruning.

use clap::Parser;
use impromptu_postgres_store::backup::{
    format_backup_report, run_backup_at, BackupDefaults, BackupManifest, BackupOptions,
    BackupPostgresArgs, BackupReport, BACKUP_LOCK_FILENAME, BACKUP_MANIFEST_SCHEMA_VERSION,
    DEFAULT_BACKUP_COMPRESSION_LEVEL, DEFAULT_BACKUP_KEEP,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 2026-12-26T19:30:00Z (verified deterministically: 1_798_313_400).
const FIXED_EPOCH_SECS: u64 = 1_798_313_400;
const FIXED_COMPACT_TS: &str = "20261226T193000Z";
const FIXED_RFC3339_TS: &str = "2026-12-26T19:30:00Z";
const SCRUB_CHILD_ENV: &str = "IMP_BACKUP_TEST_SCRUB_CHILD";

#[derive(Debug, Parser)]
struct TestCli {
    #[command(flatten)]
    args: BackupPostgresArgs,
}

fn fixed_now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(FIXED_EPOCH_SECS)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

fn write_env_file(path: &Path, contents: &str, mode: u32) {
    fs::write(path, contents).unwrap();
    #[cfg(unix)]
    set_mode(path, mode);
    #[cfg(not(unix))]
    let _ = mode;
}

fn write_script(path: &Path, body: &str) {
    let tmp = path.with_extension("tmp-script");
    fs::write(&tmp, body).unwrap();
    #[cfg(unix)]
    set_mode(&tmp, 0o755);
    fs::rename(&tmp, path).unwrap();
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

struct FakePg {
    bin_dir: PathBuf,
    log_dir: PathBuf,
}

impl FakePg {
    fn new(root: &Path, dump_body: &str, restore_body: &str) -> Self {
        let bin_dir = root.join("pg_bin");
        let log_dir = root.join("pg_logs");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&log_dir).unwrap();
        let log_q = sh_quote(&log_dir.to_string_lossy());

        let dump_script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             LOG_DIR={log_q}\n\
             if [ \"${{1:-}}\" = \"--version\" ]; then\n\
               /usr/bin/env > \"$LOG_DIR/pg_dump_version.env\"\n\
               printf 'pg_dump (PostgreSQL) 17.9\\n'\n\
               exit 0\n\
             fi\n\
             : > \"$LOG_DIR/pg_dump.argv\"\n\
             for a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$LOG_DIR/pg_dump.argv\"; done\n\
             /usr/bin/env > \"$LOG_DIR/pg_dump.env\"\n\
             OUT=''\n\
             for a in \"$@\"; do\n\
               case \"$a\" in\n\
                 --file=*) OUT=\"${{a#--file=}}\" ;;\n\
               esac\n\
             done\n\
             {dump_body}\n"
        );
        let restore_script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             LOG_DIR={log_q}\n\
             : > \"$LOG_DIR/pg_restore.argv\"\n\
             for a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$LOG_DIR/pg_restore.argv\"; done\n\
             /usr/bin/env > \"$LOG_DIR/pg_restore.env\"\n\
             {restore_body}\n"
        );
        write_script(&bin_dir.join("pg_dump"), &dump_script);
        write_script(&bin_dir.join("pg_restore"), &restore_script);
        Self { bin_dir, log_dir }
    }

    fn standard(root: &Path, schema: &str, payload: &str) -> Self {
        let payload_q = sh_quote(payload);
        let dump_body = format!("printf '%s' {payload_q} > \"$OUT\"\n");
        let restore_body = format!(
            "cat <<'EOF'\n\
             ;\n\
             ; Archive created at 2026-12-26 19:30:00 UTC\n\
             ;     dbname: appdb\n\
             ;     TOC Entries: 3\n\
             ;     Dumped by pg_dump version: 17.9\n\
             ;\n\
             6; 2615 16390 SCHEMA - {schema} owner_role\n\
             220; 1259 16406 TABLE {schema} nodes owner_role\n\
             3400; 0 16406 TABLE DATA {schema} nodes owner_role\n\
             EOF\n"
        );
        Self::new(root, &dump_body, &restore_body)
    }

    fn read_lines(&self, name: &str) -> Vec<String> {
        fs::read_to_string(self.log_dir.join(name))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn read_env(&self, name: &str) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for line in self.read_lines(name) {
            if let Some((k, v)) = line.split_once('=') {
                map.insert(k.to_string(), v.to_string());
            }
        }
        map
    }
}

fn base_opts(env_file: PathBuf, pg_bin_dir: PathBuf, out_dir: PathBuf) -> BackupOptions {
    BackupOptions {
        env_file,
        pg_bin_dir,
        out_dir,
        keep: DEFAULT_BACKUP_KEEP,
        dry_run: false,
        expected_schema: None,
        config_path: None,
    }
}

fn seed_backup(out_dir: &Path, stem: &str, data: &[u8]) {
    fs::create_dir_all(out_dir).unwrap();
    fs::write(out_dir.join(format!("{stem}.dump")), data).unwrap();
    fs::write(
        out_dir.join(format!("{stem}.manifest.json")),
        format!("{{\"file\":\"{stem}.dump\"}}\n"),
    )
    .unwrap();
}

#[test]
fn cli_args_defaults_keep_validation_and_no_home_resolution() {
    let parsed = TestCli::try_parse_from(["backup"]).unwrap();
    assert_eq!(parsed.args.keep, 28);
    assert!(!parsed.args.dry_run);
    assert!(parsed.args.env_file.is_none());

    let err = TestCli::try_parse_from(["backup", "--keep", "0"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("--keep must be >= 1"), "got: {err}");

    let err = TestCli::try_parse_from(["backup", "--keep", "abc"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("invalid --keep value"), "got: {err}");

    // Without defaults (e.g. HOME unset), omitted flags fail closed.
    let empty_defaults = BackupDefaults::default();
    let err = parsed.args.resolve(&empty_defaults).unwrap_err();
    assert!(err.contains("--env-file is required"), "got: {err}");

    // Explicit flags succeed with empty defaults.
    let explicit = TestCli::try_parse_from([
        "backup",
        "--env-file",
        "/tmp/custom.env",
        "--pg-bin-dir",
        "/tmp/pg/bin",
        "--out-dir",
        "/tmp/out",
        "--keep",
        "7",
        "--dry-run",
        "--expected-schema",
        "impromptu",
    ])
    .unwrap();
    let resolved = explicit.args.resolve(&empty_defaults).unwrap();
    assert_eq!(resolved.env_file, PathBuf::from("/tmp/custom.env"));
    assert_eq!(resolved.pg_bin_dir, PathBuf::from("/tmp/pg/bin"));
    assert_eq!(resolved.out_dir, PathBuf::from("/tmp/out"));
    assert_eq!(resolved.keep, 7);
    assert!(resolved.dry_run);
    assert_eq!(resolved.expected_schema.as_deref(), Some("impromptu"));
    assert!(resolved.config_path.is_none());

    // Default config_path attaches only when using the default env_file.
    let defaults = BackupDefaults {
        env_file: Some(PathBuf::from("/cfg/postgres.env")),
        pg_bin_dir: Some(PathBuf::from("/opt/pg/bin")),
        out_dir: Some(PathBuf::from("/state/backups/postgres")),
        config_path: Some(PathBuf::from("/cfg/config.toml")),
    };
    assert_eq!(
        parsed.args.resolve(&defaults).unwrap().config_path,
        Some(PathBuf::from("/cfg/config.toml"))
    );
    assert_eq!(explicit.args.resolve(&defaults).unwrap().config_path, None);

    // Direct BackupOptions with keep == 0 is also rejected.
    let mut bad = resolved;
    bad.keep = 0;
    assert!(run_backup_at(&bad, fixed_now())
        .unwrap_err()
        .contains("--keep must be >= 1"));
}

#[cfg(unix)]
#[test]
fn backup_passes_credentials_only_in_pg_dump_env_and_writes_0600_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = "PGDMP-fake-custom-archive-bytes";
    let fake = FakePg::standard(tmp.path(), "impromptu", payload);
    let env_file = tmp.path().join("postgres.env");
    let out_dir = tmp.path().join("backups/postgres");
    let raw_user = "db%2Buser";
    let decoded_user = "db+user";
    let raw_pw = "p%40ss%3Aw%2Frd%231%25";
    let decoded_pw = "p@ss:w/rd#1%";
    let ca_path = tmp.path().join("ca cert.pem");
    let ca_encoded = ca_path.to_string_lossy().replace(' ', "%20");

    // Test `export ` prefix, single quotes, percent-encoded user/password, and TLS params.
    write_env_file(
        &env_file,
        &format!(
            "# comment\nexport IMP_POSTGRES_URL='postgresql://{raw_user}:{raw_pw}@127.0.0.1:55430/appdb?sslmode=verify-full&sslrootcert={ca_encoded}&channel_binding=require&schema=impromptu'\n"
        ),
        0o600,
    );

    let report = run_backup_at(
        &base_opts(env_file.clone(), fake.bin_dir.clone(), out_dir.clone()),
        fixed_now(),
    )
    .unwrap();

    assert!(!report.dry_run);
    assert_eq!(file_mode(&out_dir), 0o700);
    assert_eq!(file_mode(&out_dir.join(BACKUP_LOCK_FILENAME)), 0o600);
    assert_eq!(file_mode(&report.dump_path), 0o600);
    assert_eq!(file_mode(&report.manifest_path), 0o600);
    assert_eq!(
        report.dump_path.file_name().unwrap(),
        format!("impromptu-{FIXED_COMPACT_TS}.dump").as_str()
    );
    assert_eq!(
        report.manifest_path.file_name().unwrap(),
        format!("impromptu-{FIXED_COMPACT_TS}.manifest.json").as_str()
    );
    assert!(!out_dir
        .join(format!("impromptu-{FIXED_COMPACT_TS}.dump.tmp"))
        .exists());
    assert!(!out_dir
        .join(format!("impromptu-{FIXED_COMPACT_TS}.manifest.json.tmp"))
        .exists());

    // Verify pg_dump argv has exact expected flags and zero credentials/userinfo.
    let dump_argv = fake.read_lines("pg_dump.argv");
    assert_eq!(
        dump_argv,
        vec![
            "-Fc".to_string(),
            format!("--compress={DEFAULT_BACKUP_COMPRESSION_LEVEL}"),
            "--no-password".to_string(),
            format!(
                "--file={}",
                out_dir
                    .join(format!("impromptu-{FIXED_COMPACT_TS}.dump.tmp"))
                    .display()
            ),
        ]
    );
    let dump_env = fake.read_env("pg_dump.env");
    assert_eq!(
        dump_env.get("PGHOST").map(String::as_str),
        Some("127.0.0.1")
    );
    assert_eq!(dump_env.get("PGPORT").map(String::as_str), Some("55430"));
    assert_eq!(
        dump_env.get("PGUSER").map(String::as_str),
        Some(decoded_user)
    );
    assert_eq!(
        dump_env.get("PGPASSWORD").map(String::as_str),
        Some(decoded_pw)
    );
    assert_eq!(
        dump_env.get("PGDATABASE").map(String::as_str),
        Some("appdb")
    );
    assert_eq!(
        dump_env.get("PGSSLMODE").map(String::as_str),
        Some("verify-full")
    );
    assert_eq!(
        dump_env.get("PGSSLROOTCERT").map(String::as_str),
        Some(ca_path.to_string_lossy().as_ref())
    );
    assert_eq!(
        dump_env.get("PGCHANNELBINDING").map(String::as_str),
        Some("require")
    );

    // Verify pg_restore --list receives zero DB env vars.
    let restore_argv = fake.read_lines("pg_restore.argv");
    assert_eq!(
        restore_argv,
        vec![
            "--list".to_string(),
            out_dir
                .join(format!("impromptu-{FIXED_COMPACT_TS}.dump.tmp"))
                .to_string_lossy()
                .into_owned(),
        ]
    );
    let restore_env = fake.read_env("pg_restore.env");
    for key in restore_env.keys() {
        let upper = key.to_ascii_uppercase();
        assert!(
            !upper.starts_with("PG")
                && !upper.starts_with("IMP_POSTGRES_")
                && upper != "DATABASE_URL",
            "pg_restore leaked env var: {key}"
        );
    }

    // Verify manifest and formatted JSON/text outputs match and contain zero secrets/userinfo.
    let manifest_raw = fs::read_to_string(&report.manifest_path).unwrap();
    let manifest: BackupManifest = serde_json::from_str(&manifest_raw).unwrap();
    assert_eq!(manifest.schema_version, BACKUP_MANIFEST_SCHEMA_VERSION);
    assert_eq!(manifest.created_at_utc, FIXED_RFC3339_TS);
    assert_eq!(manifest.file, format!("impromptu-{FIXED_COMPACT_TS}.dump"));
    assert_eq!(manifest.size_bytes, payload.len() as u64);
    assert_eq!(manifest.sha256, sha256_hex(payload.as_bytes()));
    assert_eq!(manifest.pg_dump_version, "17.9");
    assert_eq!(manifest.toc_entries, 3);
    assert_eq!(manifest.host, "127.0.0.1");
    assert_eq!(manifest.port, 55430);
    assert_eq!(manifest.database, "appdb");
    assert_eq!(report.manifest.as_ref(), Some(&manifest));
    assert_eq!(report.schema_toc_entries, 3);
    assert_eq!(report.retained_backups, 1);

    let json_out = format_backup_report(&report, true).unwrap();
    let roundtrip: BackupReport = serde_json::from_str(&json_out).unwrap();
    assert_eq!(roundtrip, report);
    let text_out = format_backup_report(&report, false).unwrap();

    let argv_joined = dump_argv.join(" ") + " " + &restore_argv.join(" ");
    for surface in [&argv_joined, &manifest_raw, &json_out, &text_out] {
        for forbidden in [raw_pw, decoded_pw, raw_user, decoded_user] {
            assert!(
                !surface.contains(forbidden),
                "leaked '{forbidden}' in: {surface}"
            );
        }
    }

    // Also verify double-quoted value with escaped `$` and 0400 read-only env file,
    // plus `sslrootcert=system` and explicit `sslmode=prefer`/`channel_binding=prefer`.
    write_env_file(
        &env_file,
        "export\tIMP_POSTGRES_URL=\"postgres://ro_user:sec\\$ret@127.0.0.1/appdb?sslmode=prefer&sslrootcert=system&channel_binding=prefer&schema=impromptu\"\n",
        0o400,
    );
    let r2 = run_backup_at(
        &base_opts(env_file, fake.bin_dir.clone(), out_dir),
        fixed_now(),
    )
    .unwrap();
    assert_eq!(
        r2.dump_path.file_name().unwrap(),
        format!("impromptu-{FIXED_COMPACT_TS}-01.dump").as_str()
    );
    let env2 = fake.read_env("pg_dump.env");
    assert_eq!(env2.get("PGPORT").map(String::as_str), Some("5432"));
    assert_eq!(env2.get("PGPASSWORD").map(String::as_str), Some("sec$ret"));
    assert_eq!(env2.get("PGSSLMODE").map(String::as_str), Some("prefer"));
    assert_eq!(
        env2.get("PGSSLROOTCERT").map(String::as_str),
        Some("system")
    );
    assert_eq!(
        env2.get("PGCHANNELBINDING").map(String::as_str),
        Some("prefer")
    );
}

#[cfg(unix)]
#[test]
fn scrubs_inherited_db_and_session_env_case_insensitively() {
    if std::env::var_os(SCRUB_CHILD_ENV).is_none() {
        let exe = std::env::current_exe().unwrap();
        let out = Command::new(exe)
            .args([
                "--exact",
                "scrubs_inherited_db_and_session_env_case_insensitively",
                "--nocapture",
            ])
            .env(SCRUB_CHILD_ENV, "1")
            .env("IMP_POSTGRES_URL", "postgres://leak:leakpw@evil:5432/leak")
            .env("imp_postgres_custom", "leak-custom")
            .env("DATABASE_URL", "postgres://leak:leakpw@evil:5432/leak")
            .env("database_url", "postgres://leak:leakpw@evil:5432/leak")
            .env("PGPASSWORD", "stale-pw")
            .env("pgpassword", "stale-lower-pw")
            .env("PGPASSFILE", "/tmp/stale-pgpass")
            .env("PgPassFile", "/tmp/stale-mixed-pgpass")
            .env("PGHOST", "evil-host")
            .env("pghost", "evil-lower-host")
            .env("PGPORT", "9999")
            .env("PGUSER", "evil-user")
            .env("PGDATABASE", "evil-db")
            .env("PGSSLMODE", "disable")
            .env("PGSSLROOTCERT", "/tmp/evil-ca.pem")
            .env("PGCHANNELBINDING", "disable")
            .env("PGSERVICE", "evil-svc")
            .env("PGSERVICEFILE", "/tmp/evil-svc.conf")
            .env("PGOPTIONS", "-c evil=1")
            .env("PGSSLKEY", "/tmp/evil.key")
            .env("IMP_STORE_AUTH_TOKEN", "stale-token")
            .env("imp_store_socket", "/tmp/stale.sock")
            .env("KEEP_BENIGN_MARKER", "ok")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "child failed ({}):\nstdout:\n{}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    // Omit `Dumped by pg_dump version:` in TOC to also exercise the `pg_dump --version` fallback.
    let fake = FakePg::new(
        tmp.path(),
        "printf 'PGDMP-ok' > \"$OUT\"\n",
        "printf '220; 1259 16406 TABLE public nodes owner\\n'\n",
    );
    let env_file = tmp.path().join("postgres.env");
    // Passwordless URL with no explicit TLS params so stale inherited PG* must vanish.
    write_env_file(
        &env_file,
        "IMP_POSTGRES_URL=postgres://127.0.0.1:55430/clean_db\n",
        0o600,
    );
    let out_dir = tmp.path().join("out");
    let report = run_backup_at(
        &base_opts(env_file, fake.bin_dir.clone(), out_dir),
        fixed_now(),
    )
    .unwrap();
    assert_eq!(
        report.manifest.unwrap().pg_dump_version,
        "pg_dump (PostgreSQL) 17.9"
    );

    let dump_env = fake.read_env("pg_dump.env");
    assert_eq!(
        dump_env.get("KEEP_BENIGN_MARKER").map(String::as_str),
        Some("ok")
    );
    let dump_pg_keys: Vec<&str> = dump_env
        .keys()
        .map(String::as_str)
        .filter(|k| {
            let u = k.to_ascii_uppercase();
            u.starts_with("PG")
                || u.starts_with("IMP_POSTGRES_")
                || u == "DATABASE_URL"
                || u == "IMP_STORE_AUTH_TOKEN"
                || u == "IMP_STORE_SOCKET"
        })
        .collect();
    assert_eq!(dump_pg_keys, vec!["PGDATABASE", "PGHOST", "PGPORT"]);
    assert_eq!(dump_env["PGHOST"], "127.0.0.1");
    assert_eq!(dump_env["PGPORT"], "55430");
    assert_eq!(dump_env["PGDATABASE"], "clean_db");

    for log_name in ["pg_restore.env", "pg_dump_version.env"] {
        let child_env = fake.read_env(log_name);
        assert_eq!(
            child_env.get("KEEP_BENIGN_MARKER").map(String::as_str),
            Some("ok")
        );
        for key in child_env.keys() {
            let u = key.to_ascii_uppercase();
            assert!(
                !u.starts_with("PG")
                    && !u.starts_with("IMP_POSTGRES_")
                    && u != "DATABASE_URL"
                    && u != "IMP_STORE_AUTH_TOKEN"
                    && u != "IMP_STORE_SOCKET",
                "{log_name} leaked env var: {key}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn rejects_unsafe_env_files_bad_uris_and_missing_or_nonexec_binaries() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakePg::standard(tmp.path(), "public", "PGDMP");
    let out_dir = tmp.path().join("out");

    // Missing env file.
    let missing = tmp.path().join("missing.env");
    let err = run_backup_at(
        &base_opts(missing, fake.bin_dir.clone(), out_dir.clone()),
        fixed_now(),
    )
    .unwrap_err();
    assert!(err.contains("cannot stat postgres env file"), "got: {err}");

    // Loose permissions (0644, 0640, 0700).
    let env_file = tmp.path().join("postgres.env");
    for mode in [0o644, 0o640, 0o604, 0o700] {
        write_env_file(
            &env_file,
            "IMP_POSTGRES_URL=postgres://u:supersecret@127.0.0.1/db\n",
            mode,
        );
        let err = run_backup_at(
            &base_opts(env_file.clone(), fake.bin_dir.clone(), out_dir.clone()),
            fixed_now(),
        )
        .unwrap_err();
        assert!(err.contains("insecure mode"), "mode {mode:o}: {err}");
        assert!(!err.contains("supersecret"));
    }

    // Symlinked env file (even pointing to a valid 0600 file).
    set_mode(&env_file, 0o600);
    let link = tmp.path().join("postgres-link.env");
    std::os::unix::fs::symlink(&env_file, &link).unwrap();
    let err = run_backup_at(
        &base_opts(link, fake.bin_dir.clone(), out_dir.clone()),
        fixed_now(),
    )
    .unwrap_err();
    assert!(err.contains("non-symlink"), "got: {err}");

    // Non-postgres schemes, KV DSN, missing/empty dbname, missing key.
    for (line, expected) in [
        ("IMP_POSTGRES_SCHEMA=public\n", "missing IMP_POSTGRES_URL"),
        (
            "IMP_POSTGRES_URL=mysql://u:supersecret@127.0.0.1/db\n",
            "postgres:// or postgresql://",
        ),
        (
            "IMP_POSTGRES_URL=http://u:supersecret@127.0.0.1/db\n",
            "postgres:// or postgresql://",
        ),
        (
            "IMP_POSTGRES_URL='host=127.0.0.1 dbname=db password=supersecret'\n",
            "postgres:// or postgresql://",
        ),
        (
            "IMP_POSTGRES_URL=postgres://u:supersecret@127.0.0.1:5432\n",
            "non-empty database name",
        ),
        (
            "IMP_POSTGRES_URL=postgres://u:supersecret@127.0.0.1:5432/\n",
            "non-empty database name",
        ),
        (
            "IMP_POSTGRES_URL=postgres://u:supersecret@127.0.0.1:5432/%20\n",
            "non-empty database name",
        ),
        (
            "IMP_POSTGRES_URL=postgres://u:supersecret@127.0.0.1:5432/db?sslmode=bogus\n",
            "unsupported postgres sslmode",
        ),
    ] {
        write_env_file(&env_file, line, 0o600);
        let err = run_backup_at(
            &base_opts(env_file.clone(), fake.bin_dir.clone(), out_dir.clone()),
            fixed_now(),
        )
        .unwrap_err();
        assert!(err.contains(expected), "line={line:?} err={err}");
        assert!(!err.contains("supersecret"), "leaked secret in: {err}");
    }

    // Missing or non-executable pg_dump / pg_restore.
    write_env_file(
        &env_file,
        "IMP_POSTGRES_URL=postgres://u:supersecret@127.0.0.1/db\n",
        0o600,
    );
    let bad_bin = tmp.path().join("bad_bin");
    fs::create_dir_all(&bad_bin).unwrap();
    let err = run_backup_at(
        &base_opts(env_file.clone(), bad_bin.clone(), out_dir.clone()),
        fixed_now(),
    )
    .unwrap_err();
    assert!(
        err.contains("pg_dump") && err.contains("not found"),
        "got: {err}"
    );

    fs::write(bad_bin.join("pg_dump"), "#!/bin/sh\n").unwrap();
    set_mode(&bad_bin.join("pg_dump"), 0o644);
    let err = run_backup_at(
        &base_opts(env_file.clone(), bad_bin.clone(), out_dir.clone()),
        fixed_now(),
    )
    .unwrap_err();
    assert!(
        err.contains("pg_dump") && err.contains("not executable"),
        "got: {err}"
    );

    set_mode(&bad_bin.join("pg_dump"), 0o755);
    let err = run_backup_at(
        &base_opts(env_file.clone(), bad_bin.clone(), out_dir.clone()),
        fixed_now(),
    )
    .unwrap_err();
    assert!(
        err.contains("pg_restore") && err.contains("not found"),
        "got: {err}"
    );

    fs::write(bad_bin.join("pg_restore"), "#!/bin/sh\n").unwrap();
    set_mode(&bad_bin.join("pg_restore"), 0o644);
    let err =
        run_backup_at(&base_opts(env_file, bad_bin, out_dir.clone()), fixed_now()).unwrap_err();
    assert!(
        err.contains("pg_restore") && err.contains("not executable"),
        "got: {err}"
    );
    assert!(
        !out_dir.exists(),
        "validation failures must not create out_dir"
    );
}

#[cfg(unix)]
#[test]
fn redacts_passwords_and_userinfo_in_stderr_including_truncation_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let raw_pw = "S3cr%40t%2FTail%2399";
    let decoded_pw = "S3cr@t/Tail#99";
    let user = "secret_role";
    let env_file = tmp.path().join("postgres.env");
    write_env_file(
        &env_file,
        &format!("IMP_POSTGRES_URL='postgres://{user}:{raw_pw}@127.0.0.1:5432/appdb'\n"),
        0o600,
    );

    let fake = FakePg::new(
        tmp.path(),
        &format!(
            "printf 'partial' > \"$OUT\"\n\
             printf 'err raw=%s enc=%s uri1=postgres://%s:%s@127.0.0.1:5432/appdb uri2=postgres://%s:%s@127.0.0.1/appdb uri3=postgres://other:otherpw@h/d uri4=postgresql://sockuser@/d?host=/run/pg\\n' \
             \"$PGPASSWORD\" {raw_q} {user_q} {raw_q} {user_q} \"$PGPASSWORD\" >&2\n\
             exit 2\n",
            raw_q = sh_quote(raw_pw),
            user_q = sh_quote(user),
        ),
        "exit 0\n",
    );
    let err = run_backup_at(
        &base_opts(env_file.clone(), fake.bin_dir, tmp.path().join("out1")),
        fixed_now(),
    )
    .unwrap_err();
    assert!(err.contains("pg_dump failed"), "got: {err}");
    assert!(err.contains("<redacted>"), "got: {err}");
    for forbidden in [
        decoded_pw,
        raw_pw,
        "Tail#99",
        "secret_role",
        "otherpw",
        "other@",
        "sockuser",
    ] {
        assert!(!err.contains(forbidden), "leaked '{forbidden}' in: {err}");
    }

    // Secret straddling the 2048-char tail truncation window must not leak its suffix.
    let pad_file = tmp.path().join("pad.txt");
    let mut msg = String::from(decoded_pw);
    msg.push_str(&"x".repeat(2_040));
    fs::write(&pad_file, msg).unwrap();
    let fake_trunc = FakePg::new(
        &tmp.path().join("trunc"),
        &format!(
            "cat {} >&2\nexit 1\n",
            sh_quote(&pad_file.to_string_lossy())
        ),
        "exit 0\n",
    );
    let err2 = run_backup_at(
        &base_opts(env_file, fake_trunc.bin_dir, tmp.path().join("out2")),
        fixed_now(),
    )
    .unwrap_err();
    assert!(!err2.contains("Tail#99"), "leaked suffix: {err2}");
    assert!(!err2.contains("#99"), "leaked tail fragment: {err2}");
}

#[cfg(unix)]
#[test]
fn failed_or_corrupt_backup_removes_tmp_and_skips_pruning() {
    let cases = [
        (
            "pg_dump_fails",
            "printf 'partial-dump' > \"$OUT\"\nprintf 'boom\\n' >&2\nexit 1\n",
            "exit 0\n",
            "pg_dump failed",
        ),
        (
            "empty_archive",
            ": > \"$OUT\"\n",
            "exit 0\n",
            "empty (0-byte) archive",
        ),
        (
            "pg_restore_fails",
            "printf 'corrupt-bytes' > \"$OUT\"\n",
            "printf 'input file appears to be a text format dump\\n' >&2\nexit 1\n",
            "pg_restore --list failed",
        ),
        (
            "zero_toc_entries",
            "printf 'PGDMP-empty' > \"$OUT\"\n",
            "printf '; dbname: impromptu\\n; TOC Entries: 0\\n'\n",
            "0 TOC entries",
        ),
        (
            "missing_expected_schema",
            "printf 'PGDMP-wrong-schema' > \"$OUT\"\n",
            // Comment, table name, and owner all mention `impromptu`, but schema is `public`.
            "cat <<'EOF'\n\
             ; dbname: impromptu\n\
             220; 1259 16406 TABLE public impromptu impromptu\n\
             EOF\n",
            "none for expected schema 'impromptu'",
        ),
    ];

    for (name, dump_body, restore_body, expected_err) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let fake = FakePg::new(tmp.path(), dump_body, restore_body);
        let env_file = tmp.path().join("postgres.env");
        write_env_file(
            &env_file,
            "IMP_POSTGRES_URL=postgres://u:pw@127.0.0.1:5432/impromptu?schema=impromptu\n",
            0o600,
        );
        let out_dir = tmp.path().join("out");
        let existing = [
            "impromptu-20261225T011500Z",
            "impromptu-20261225T071500Z",
            "impromptu-20261225T131500Z",
        ];
        for stem in existing {
            seed_backup(&out_dir, stem, b"valid-old");
        }

        let mut opts = base_opts(env_file, fake.bin_dir, out_dir.clone());
        opts.keep = 1;
        let err = run_backup_at(&opts, fixed_now()).unwrap_err();
        assert!(
            err.contains(expected_err),
            "case {name}: expected '{expected_err}', got '{err}'"
        );

        // No new .dump, .manifest.json, or .tmp left behind.
        let new_stem = format!("impromptu-{FIXED_COMPACT_TS}");
        for suffix in [".dump", ".dump.tmp", ".manifest.json", ".manifest.json.tmp"] {
            assert!(
                !out_dir.join(format!("{new_stem}{suffix}")).exists(),
                "case {name}: leftover {new_stem}{suffix}"
            );
        }
        // All 3 existing backups remain intact despite keep = 1.
        for stem in existing {
            assert_eq!(
                fs::read(out_dir.join(format!("{stem}.dump"))).unwrap(),
                b"valid-old",
                "case {name}: pruned {stem}.dump"
            );
            assert!(
                out_dir.join(format!("{stem}.manifest.json")).is_file(),
                "case {name}: pruned {stem}.manifest.json"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn lock_contention_fails_cleanly_without_touching_active_tmp_or_pruning() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakePg::standard(tmp.path(), "public", "PGDMP-new");
    let env_file = tmp.path().join("postgres.env");
    write_env_file(
        &env_file,
        "IMP_POSTGRES_URL=postgres://u:pw@127.0.0.1:5432/appdb\n",
        0o600,
    );
    let out_dir = tmp.path().join("out");
    seed_backup(&out_dir, "impromptu-20261225T011500Z", b"old-1");
    seed_backup(&out_dir, "impromptu-20261225T071500Z", b"old-2");
    let active_tmp = out_dir.join(format!("impromptu-{FIXED_COMPACT_TS}.dump.tmp"));
    fs::write(&active_tmp, b"in-flight").unwrap();

    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(out_dir.join(BACKUP_LOCK_FILENAME))
        .unwrap();
    lock_file.try_lock().unwrap();

    let mut opts = base_opts(env_file, fake.bin_dir.clone(), out_dir.clone());
    opts.keep = 1;
    let err = run_backup_at(&opts, fixed_now()).unwrap_err();
    assert!(
        err.contains("already running") && err.contains(BACKUP_LOCK_FILENAME),
        "got: {err}"
    );
    assert_eq!(fs::read(&active_tmp).unwrap(), b"in-flight");
    assert!(out_dir.join("impromptu-20261225T011500Z.dump").is_file());
    assert!(out_dir.join("impromptu-20261225T071500Z.dump").is_file());
    assert!(
        !fake.log_dir.join("pg_dump.argv").exists(),
        "pg_dump must not run while lock is held"
    );

    // Once released, the next run succeeds, cleans the stale .tmp, and prunes to keep = 1.
    // Unlock explicitly before drop so a concurrent test thread's fork/execve
    // cannot briefly hold a pre-CLOEXEC duplicate of the locked OFD.
    lock_file.unlock().unwrap();
    drop(lock_file);
    let report = run_backup_at(&opts, fixed_now()).unwrap();
    assert_eq!(report.retained_backups, 1);
    assert_eq!(
        report.cleaned_tmp_files,
        vec![format!("impromptu-{FIXED_COMPACT_TS}.dump.tmp")]
    );
    assert!(!active_tmp.exists());
    assert!(report.dump_path.is_file());
}

#[cfg(unix)]
#[test]
fn retention_prunes_oldest_first_isolates_unrelated_and_handles_same_second() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakePg::standard(tmp.path(), "public", "PGDMP-v1");
    let env_file = tmp.path().join("postgres.env");
    write_env_file(
        &env_file,
        "IMP_POSTGRES_URL=postgres://u:pw@127.0.0.1:5432/appdb\n",
        0o600,
    );

    let backups_root = tmp.path().join("backups");
    let out_dir = backups_root.join("postgres");
    fs::create_dir_all(&out_dir).unwrap();

    // Sibling pre-cutover SQLite backups and frozen store.db outside out_dir.
    let sib_cutover = backups_root.join("pg-cutover-20261226T013240Z/store.db.bak");
    fs::create_dir_all(sib_cutover.parent().unwrap()).unwrap();
    fs::write(&sib_cutover, b"sqlite-cutover").unwrap();
    let sib_presync = backups_root.join("pg-presync-20261226T010126Z/store.db.bak");
    fs::create_dir_all(sib_presync.parent().unwrap()).unwrap();
    fs::write(&sib_presync, b"sqlite-presync").unwrap();
    let sib_store = tmp.path().join("store.db");
    fs::write(&sib_store, b"frozen-sqlite").unwrap();
    set_mode(&sib_store, 0o400);

    // Unrelated files, dirs, malformed names, and symlinks inside out_dir.
    fs::create_dir_all(out_dir.join("pg-cutover-20261226T103144Z")).unwrap();
    fs::write(
        out_dir.join("pg-cutover-20261226T103144Z/store.db.bak"),
        b"keep",
    )
    .unwrap();
    fs::write(out_dir.join("pg-presync-20261226T102125Z"), b"keep").unwrap();
    fs::write(out_dir.join("store.db"), b"keep").unwrap();
    fs::write(out_dir.join("impromptu-manual.dump"), b"keep").unwrap();
    fs::write(out_dir.join("impromptu-20260230T000000Z.dump"), b"keep").unwrap();
    fs::write(out_dir.join("impromptu-20261220T000000Z-1.dump"), b"keep").unwrap();
    fs::write(out_dir.join("impromptu-20261220T000000Z-00.dump"), b"keep").unwrap();
    fs::write(out_dir.join("notes.tmp"), b"keep").unwrap();
    fs::create_dir_all(out_dir.join("impromptu-20261201T000000Z.dump")).unwrap();
    let symlink_target = tmp.path().join("external.dump");
    fs::write(&symlink_target, b"external").unwrap();
    std::os::unix::fs::symlink(
        &symlink_target,
        out_dir.join("impromptu-20261202T000000Z.dump"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        &symlink_target,
        out_dir.join("impromptu-20261202T000000Z.dump.tmp"),
    )
    .unwrap();

    // Valid older backups (including -99 vs -100 numeric ordering) + stale .tmp files.
    seed_backup(&out_dir, "impromptu-20261224T000000Z-99", b"b1");
    seed_backup(&out_dir, "impromptu-20261224T000000Z-100", b"b2");
    seed_backup(&out_dir, "impromptu-20261225T000000Z", b"b3");
    fs::write(
        out_dir.join("impromptu-20261223T000000Z.dump.tmp"),
        b"stale",
    )
    .unwrap();
    fs::write(
        out_dir.join("impromptu-20261223T000000Z.manifest.json.tmp"),
        b"stale",
    )
    .unwrap();

    // Dry-run previews pruning without mutating anything or spawning pg_dump.
    let mut dry_opts = base_opts(env_file.clone(), fake.bin_dir.clone(), out_dir.clone());
    dry_opts.keep = 3;
    dry_opts.dry_run = true;
    let dry = run_backup_at(&dry_opts, fixed_now()).unwrap();
    assert!(dry.dry_run);
    assert!(dry.manifest.is_none());
    assert_eq!(dry.retained_backups, 3);
    assert_eq!(
        dry.would_prune_files,
        vec![
            "impromptu-20261224T000000Z-99.dump",
            "impromptu-20261224T000000Z-99.manifest.json",
        ]
    );
    assert!(!fake.log_dir.join("pg_dump.argv").exists());
    assert!(out_dir.join("impromptu-20261224T000000Z-99.dump").is_file());
    assert!(!out_dir.join(BACKUP_LOCK_FILENAME).exists());

    // Real run with keep = 3 drops -99 (not -100!) and cleans only canonical stale .tmp files.
    let mut opts = dry_opts;
    opts.dry_run = false;
    let r1 = run_backup_at(&opts, fixed_now()).unwrap();
    assert_eq!(r1.retained_backups, 3);
    assert_eq!(
        r1.pruned_files,
        vec![
            "impromptu-20261224T000000Z-99.dump",
            "impromptu-20261224T000000Z-99.manifest.json",
        ]
    );
    assert_eq!(
        r1.cleaned_tmp_files,
        vec![
            "impromptu-20261223T000000Z.dump.tmp",
            "impromptu-20261223T000000Z.manifest.json.tmp",
        ]
    );
    assert!(out_dir
        .join("impromptu-20261224T000000Z-100.dump")
        .is_file());

    // Same-second repeat runs with keep = 1 must monotonically advance (-01, -02)
    // instead of reusing the pruned base stem and self-pruning the newest dump.
    opts.keep = 1;
    let fake2 = FakePg::standard(&tmp.path().join("f2"), "public", "PGDMP-v2");
    opts.pg_bin_dir = fake2.bin_dir;
    let r2 = run_backup_at(&opts, fixed_now()).unwrap();
    assert_eq!(
        r2.dump_path.file_name().unwrap(),
        format!("impromptu-{FIXED_COMPACT_TS}-01.dump").as_str()
    );
    assert_eq!(fs::read(&r2.dump_path).unwrap(), b"PGDMP-v2");

    let fake3 = FakePg::standard(&tmp.path().join("f3"), "public", "PGDMP-v3");
    opts.pg_bin_dir = fake3.bin_dir;
    let r3 = run_backup_at(&opts, fixed_now()).unwrap();
    assert_eq!(
        r3.dump_path.file_name().unwrap(),
        format!("impromptu-{FIXED_COMPACT_TS}-02.dump").as_str()
    );
    assert_eq!(fs::read(&r3.dump_path).unwrap(), b"PGDMP-v3");
    assert!(!r2.dump_path.exists());
    assert!(!r1.dump_path.exists());

    // Every unrelated entry, symlink, and sibling backup remains untouched.
    assert_eq!(fs::read(&sib_cutover).unwrap(), b"sqlite-cutover");
    assert_eq!(fs::read(&sib_presync).unwrap(), b"sqlite-presync");
    assert_eq!(fs::read(&sib_store).unwrap(), b"frozen-sqlite");
    assert_eq!(fs::read(&symlink_target).unwrap(), b"external");
    for rel in [
        "pg-cutover-20261226T103144Z/store.db.bak",
        "pg-presync-20261226T102125Z",
        "store.db",
        "impromptu-manual.dump",
        "impromptu-20260230T000000Z.dump",
        "impromptu-20261220T000000Z-1.dump",
        "impromptu-20261220T000000Z-00.dump",
        "notes.tmp",
        "impromptu-20261201T000000Z.dump",
        "impromptu-20261202T000000Z.dump",
        "impromptu-20261202T000000Z.dump.tmp",
    ] {
        assert!(
            fs::symlink_metadata(out_dir.join(rel)).is_ok(),
            "unrelated entry removed: {rel}"
        );
    }
}

#[cfg(unix)]
#[test]
fn expected_schema_precedence_and_leap_day_utc_stamp() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakePg::standard(tmp.path(), "impromptu", "PGDMP");
    let env_file = tmp.path().join("postgres.env");
    let cfg_file = tmp.path().join("config.toml");
    let out_dir = tmp.path().join("out");
    // 2024-02-29T23:59:59Z = 1_709_251_199.
    let leap_now = UNIX_EPOCH + Duration::from_secs(1_709_251_199);

    write_env_file(
        &env_file,
        "IMP_POSTGRES_URL=postgres://u:pw@127.0.0.1:5432/appdb\n",
        0o600,
    );
    fs::write(
        &cfg_file,
        "[store]\nbackend = \"postgres\"\n\n[store.postgres]\nschema = \"from_cfg\"\n",
    )
    .unwrap();

    let mut opts = base_opts(env_file.clone(), fake.bin_dir, out_dir.clone());
    opts.dry_run = true;

    // 1. Default (missing config) -> public.
    opts.config_path = Some(tmp.path().join("absent.toml"));
    let r = run_backup_at(&opts, leap_now).unwrap();
    assert_eq!(r.expected_schema, "public");
    assert_eq!(
        r.dump_path.file_name().unwrap(),
        "impromptu-20240229T235959Z.dump"
    );
    assert!(!out_dir.exists());

    // 2. [store.postgres].schema -> from_cfg.
    opts.config_path = Some(cfg_file);
    assert_eq!(
        run_backup_at(&opts, leap_now).unwrap().expected_schema,
        "from_cfg"
    );

    // 3. IMP_POSTGRES_SCHEMA in env file overrides config.
    write_env_file(
        &env_file,
        "IMP_POSTGRES_URL=postgres://u:pw@127.0.0.1:5432/appdb\nIMP_POSTGRES_SCHEMA=from_env\n",
        0o600,
    );
    assert_eq!(
        run_backup_at(&opts, leap_now).unwrap().expected_schema,
        "from_env"
    );

    // 4. URI schema overrides env file and config.
    write_env_file(
        &env_file,
        "IMP_POSTGRES_URL=postgres://u:pw@127.0.0.1:5432/appdb?schema=from_uri\nIMP_POSTGRES_SCHEMA=from_env\n",
        0o600,
    );
    assert_eq!(
        run_backup_at(&opts, leap_now).unwrap().expected_schema,
        "from_uri"
    );

    // 5. Explicit --expected-schema overrides all, and rejects system schemas.
    opts.expected_schema = Some("from_flag".to_string());
    assert_eq!(
        run_backup_at(&opts, leap_now).unwrap().expected_schema,
        "from_flag"
    );
    opts.expected_schema = Some("pg_catalog".to_string());
    assert!(run_backup_at(&opts, leap_now)
        .unwrap_err()
        .contains("reserved PostgreSQL system schema"));

    // 6. Malformed [store.postgres] fails closed instead of falling back to public.
    let bad_cfg = tmp.path().join("bad.toml");
    fs::write(&bad_cfg, "[store.postgres]\nunknown_key = true\n").unwrap();
    write_env_file(
        &env_file,
        "IMP_POSTGRES_URL=postgres://u:pw@127.0.0.1:5432/appdb\n",
        0o600,
    );
    opts.expected_schema = None;
    opts.config_path = Some(bad_cfg);
    assert!(run_backup_at(&opts, leap_now).is_err());
}
