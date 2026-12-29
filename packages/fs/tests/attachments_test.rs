//! Security-boundary, browsing, search, upload, and live NDJSON RPC tests for the `packages/fs`
//! workspace/local file attachment source (`attachments/{list,read,upload}`).

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use impromptu_fs::attachments::{
    list_attachments, read_attachment, upload_attachment, AttachmentErrorCode, AttachmentItemKind,
    AttachmentListParams, AttachmentReadParams, AttachmentUploadParams, FsAttachmentErrorReason,
    FsAttachmentScope, ATTACHMENT_SOURCE_FILES, MAX_FS_ATTACHMENT_BYTES, METHOD_ATTACHMENTS_LIST,
    METHOD_ATTACHMENTS_READ, METHOD_ATTACHMENTS_UPLOAD,
};
use impromptu_fs::SafeFs;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Minimal valid 1x1 transparent PNG.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, bytes).expect("write file");
}

fn seed_workspace() -> (TempDir, TempDir) {
    let ws = tempfile::tempdir().expect("workspace tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    let root = ws.path();

    write_file(&outside.path().join("secret.txt"), b"outside secret");
    write_file(&outside.path().join("dir/nested.txt"), b"outside nested");

    write_file(&root.join("README.md"), b"# Hello workspace\n");
    write_file(&root.join("config.json"), br#"{"ok":true}"#);
    write_file(&root.join("diagram.svg"), b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>");
    write_file(&root.join("icon.png"), TINY_PNG);
    write_file(&root.join("empty.txt"), b"");
    write_file(&root.join("src/main.rs"), b"fn main() {}\n");
    write_file(&root.join("src/alpha_helper.rs"), b"pub fn alpha() {}\n");
    write_file(&root.join("docs/alpha.md"), b"alpha docs\n");
    write_file(&root.join("docs/notes_alpha.md"), b"notes about alpha\n");
    write_file(&root.join(".gitignore"), b"ignored.log\n");
    write_file(&root.join("ignored.log"), b"should stay hidden from search\n");
    write_file(&root.join("target/debug/out.txt"), b"build artifact\n");

    // Binary payloads.
    write_file(&root.join("blob.bin"), b"abc\0def");
    write_file(&root.join("bad_utf8.txt"), &[0xff, 0xfe, 0xfd]);
    write_file(&root.join("fake.png"), &[0x00, 0x01, 0x02, 0x03, 0x04, 0x05]);
    write_file(&root.join("doc.pdf"), b"%PDF-1.7\n\x00\x01binary");

    // Sensitive credential files & directories.
    for rel in [
        ".env",
        ".env.local",
        ".env.production",
        ".env.example",
        ".envrc",
        "id_rsa",
        "id_ed25519",
        "server.pem",
        "tls.key",
        "api.token",
        "token.json",
        "tokens.json",
        "credentials.json",
        ".ssh/config",
        ".git/config",
    ] {
        write_file(&root.join(rel), b"top-secret");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(root.join("README.md"), root.join("readme_link.md")).expect("safe symlink");
        symlink(outside.path().join("secret.txt"), root.join("escape_file.txt"))
            .expect("escaping file symlink");
        symlink(outside.path().join("dir"), root.join("escape_dir"))
            .expect("escaping dir symlink");
        symlink(outside.path().join("missing.txt"), root.join("escape_dangling.txt"))
            .expect("dangling escaping symlink");
        symlink(root.join(".env"), root.join("env_alias.txt")).expect("env symlink");
        symlink(root.join("api.token"), root.join("token_alias.txt")).expect("token symlink");
    }

    (ws, outside)
}

fn read_err(
    scope: &FsAttachmentScope,
    item_id: &str,
    max_bytes: Option<usize>,
) -> (AttachmentErrorCode, FsAttachmentErrorReason, String) {
    let resp = read_attachment(
        scope,
        &AttachmentReadParams {
            source_id: ATTACHMENT_SOURCE_FILES.to_string(),
            item_id: item_id.to_string(),
            max_bytes,
        },
    );
    assert!(!resp.ok, "expected rejection for {item_id:?}, got {resp:?}");
    let err = resp.error.expect("error payload");
    (err.code, err.reason, err.message)
}

#[test]
fn list_browses_dirs_first_hides_secrets_and_escapes_and_searches_recursively() {
    let (ws, _outside) = seed_workspace();
    let scope = FsAttachmentScope::for_root(ws.path());

    let root_list = list_attachments(
        &scope,
        &AttachmentListParams {
            source_id: ATTACHMENT_SOURCE_FILES.into(),
            ..Default::default()
        },
    );
    assert!(root_list.ok, "root list failed: {:?}", root_list.error);
    assert_eq!(root_list.path, "");
    assert_eq!(root_list.parent_path, None);

    let labels: Vec<&str> = root_list.items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"docs"), "labels={labels:?}");
    assert!(labels.contains(&"src"), "labels={labels:?}");
    assert!(labels.contains(&"README.md"), "labels={labels:?}");
    assert!(labels.contains(&"icon.png"), "labels={labels:?}");
    #[cfg(unix)]
    assert!(labels.contains(&"readme_link.md"), "safe internal symlink visible: {labels:?}");

    // Directories must precede files and each partition must be sorted.
    let first_file_idx = root_list
        .items
        .iter()
        .position(|i| i.kind == AttachmentItemKind::File)
        .expect("at least one file");
    assert!(root_list.items[..first_file_idx]
        .iter()
        .all(|i| i.kind == AttachmentItemKind::Dir));
    assert!(root_list.items[first_file_idx..]
        .iter()
        .all(|i| i.kind == AttachmentItemKind::File));

    // Sensitive files, .git/.ssh, and escaping or secret-targeting symlinks are never listed.
    for forbidden in [
        ".git",
        ".ssh",
        ".env",
        ".env.local",
        ".env.production",
        ".env.example",
        ".envrc",
        "id_rsa",
        "id_ed25519",
        "server.pem",
        "tls.key",
        "api.token",
        "token.json",
        "tokens.json",
        "credentials.json",
        "escape_file.txt",
        "escape_dir",
        "escape_dangling.txt",
        "env_alias.txt",
        "token_alias.txt",
    ] {
        assert!(!labels.contains(&forbidden), "leaked forbidden entry {forbidden:?} in {labels:?}");
    }

    // Subdirectory drill-down sets parent_path and returns relative IDs.
    let sub = list_attachments(
        &scope,
        &AttachmentListParams {
            source_id: ATTACHMENT_SOURCE_FILES.into(),
            path: Some("src".into()),
            ..Default::default()
        },
    );
    assert!(sub.ok, "src list failed: {:?}", sub.error);
    assert_eq!(sub.path, "src");
    assert_eq!(sub.parent_path.as_deref(), Some(""));
    let sub_ids: Vec<&str> = sub.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(sub_ids, vec!["src/alpha_helper.rs", "src/main.rs"]);

    // Recursive search ranks filename-prefix matches before substring matches.
    let search = list_attachments(
        &scope,
        &AttachmentListParams {
            source_id: ATTACHMENT_SOURCE_FILES.into(),
            query: Some("alpha".into()),
            ..Default::default()
        },
    );
    assert!(search.ok, "search failed: {:?}", search.error);
    let search_ids: Vec<&str> = search.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(search_ids.len(), 3, "search_ids={search_ids:?}");
    assert_eq!(search_ids[2], "docs/notes_alpha.md", "prefix matches rank first: {search_ids:?}");

    // Search respects .gitignore, SKIP_DIRS, and secret filtering.
    for q in ["ignored", "out.txt", "env", "token", "escape", "credentials", "id_rsa"] {
        let r = list_attachments(
            &scope,
            &AttachmentListParams {
                source_id: ATTACHMENT_SOURCE_FILES.into(),
                query: Some(q.into()),
                ..Default::default()
            },
        );
        assert!(r.ok, "search {q} failed: {:?}", r.error);
        assert!(r.items.is_empty(), "search {q:?} leaked {:?}", r.items);
    }

    // Limit + truncated flag.
    let limited = list_attachments(
        &scope,
        &AttachmentListParams {
            source_id: ATTACHMENT_SOURCE_FILES.into(),
            limit: Some(2),
            ..Default::default()
        },
    );
    assert!(limited.ok);
    assert_eq!(limited.items.len(), 2);
    assert!(limited.truncated);
}

#[test]
fn read_allows_safe_text_and_raster_images_and_rejects_unsafe_inputs() {
    let (ws, outside) = seed_workspace();
    let scope = FsAttachmentScope::for_root(ws.path());

    // Valid UTF-8 text, SVG (served as non-active XML), JSON, and PNG.
    for (id, expected_mime, expected_bytes) in [
        ("README.md", "text/markdown", b"# Hello workspace\n".as_slice()),
        ("src/main.rs", "text/x-rust", b"fn main() {}\n".as_slice()),
        ("config.json", "application/json", br#"{"ok":true}"#.as_slice()),
        (
            "diagram.svg",
            "application/xml",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".as_slice(),
        ),
        ("icon.png", "image/png", TINY_PNG),
    ] {
        let resp = read_attachment(
            &scope,
            &AttachmentReadParams {
                source_id: ATTACHMENT_SOURCE_FILES.into(),
                item_id: id.into(),
                max_bytes: None,
            },
        );
        assert!(resp.ok, "expected {id} to succeed, got {:?}", resp.error);
        let att = resp.attachment.expect("attachment payload");
        assert_eq!(att.mime_type, expected_mime, "mime for {id}");
        assert_eq!(att.size_bytes, expected_bytes.len());
        assert_eq!(B64.decode(&att.data_base64).unwrap(), expected_bytes);
        assert_eq!(att.path.as_deref(), Some(id));
    }

    // Absolute path inside workspace root is accepted and normalized to relative path.
    let abs_inside = fs::canonicalize(ws.path().join("README.md")).unwrap();
    let abs_resp = read_attachment(
        &scope,
        &AttachmentReadParams {
            source_id: ATTACHMENT_SOURCE_FILES.into(),
            item_id: abs_inside.to_string_lossy().into_owned(),
            max_bytes: None,
        },
    );
    assert!(abs_resp.ok, "abs inside failed: {:?}", abs_resp.error);
    assert_eq!(abs_resp.attachment.unwrap().path.as_deref(), Some("README.md"));

    #[cfg(unix)]
    {
        let link_resp = read_attachment(
            &scope,
            &AttachmentReadParams {
                source_id: ATTACHMENT_SOURCE_FILES.into(),
                item_id: "readme_link.md".into(),
                max_bytes: None,
            },
        );
        assert!(link_resp.ok, "safe internal symlink failed: {:?}", link_resp.error);
    }

    // Path traversal.
    for bad in ["../secret.txt", "src/../README.md", "..\\secret.txt"] {
        let (code, reason, _) = read_err(&scope, bad, None);
        assert_eq!(code, AttachmentErrorCode::Forbidden, "bad={bad}");
        assert_eq!(reason, FsAttachmentErrorReason::PathTraversal, "bad={bad}");
    }

    // NUL byte and backslash.
    for bad in ["README.md\0.txt", "src\\main.rs", ""] {
        let (code, reason, _) = read_err(&scope, bad, None);
        assert_eq!(code, AttachmentErrorCode::InvalidRequest, "bad={bad:?}");
        assert_eq!(reason, FsAttachmentErrorReason::InvalidPath, "bad={bad:?}");
    }

    // Home expansion and absolute paths outside root (existing and missing return identical code).
    let outside_existing = outside.path().join("secret.txt").to_string_lossy().into_owned();
    let outside_missing = outside.path().join("does_not_exist.txt").to_string_lossy().into_owned();
    for bad in ["~/foo.txt", outside_existing.as_str(), outside_missing.as_str()] {
        let (code, reason, _) = read_err(&scope, bad, None);
        assert_eq!(code, AttachmentErrorCode::Forbidden, "bad={bad}");
        assert_eq!(reason, FsAttachmentErrorReason::OutsideWorkspace, "bad={bad}");
    }

    // Symlink escapes and symlinks to sensitive files.
    #[cfg(unix)]
    {
        for bad in [
            "escape_file.txt",
            "escape_dir",
            "escape_dir/nested.txt",
            "escape_dir/missing.txt",
            "escape_dangling.txt",
        ] {
            let (code, reason, _) = read_err(&scope, bad, None);
            assert_eq!(code, AttachmentErrorCode::Forbidden, "bad={bad}");
            assert_eq!(reason, FsAttachmentErrorReason::SymlinkEscape, "bad={bad}");
        }
        for bad in ["env_alias.txt", "token_alias.txt"] {
            let (code, reason, _) = read_err(&scope, bad, None);
            assert_eq!(code, AttachmentErrorCode::Forbidden, "bad={bad}");
            assert_eq!(reason, FsAttachmentErrorReason::SensitiveFile, "bad={bad}");
        }
    }

    // Sensitive credential files (including nonexistent .env.secret so there is no oracle).
    for bad in [
        ".env",
        ".env.local",
        ".env.production",
        ".env.example",
        ".env.secret",
        ".envrc",
        "id_rsa",
        "id_ed25519",
        "server.pem",
        "tls.key",
        "api.token",
        "token.json",
        "tokens.json",
        "credentials.json",
        ".ssh/config",
        ".git/config",
    ] {
        let (code, reason, _) = read_err(&scope, bad, None);
        assert_eq!(code, AttachmentErrorCode::Forbidden, "bad={bad}");
        assert_eq!(reason, FsAttachmentErrorReason::SensitiveFile, "bad={bad}");
    }

    // Directories and empty file.
    for bad in ["src", "."] {
        let (code, reason, _) = read_err(&scope, bad, None);
        assert_eq!(code, AttachmentErrorCode::InvalidRequest, "bad={bad}");
        assert_eq!(reason, FsAttachmentErrorReason::IsDirectory, "bad={bad}");
    }
    let (code, reason, _) = read_err(&scope, "empty.txt", None);
    assert_eq!((code, reason), (AttachmentErrorCode::InvalidRequest, FsAttachmentErrorReason::EmptyFile));

    // Binary / unsupported payloads.
    for bad in ["blob.bin", "bad_utf8.txt", "fake.png", "doc.pdf"] {
        let (code, reason, _) = read_err(&scope, bad, None);
        assert_eq!(code, AttachmentErrorCode::UnsupportedMediaType, "bad={bad}");
        assert_eq!(reason, FsAttachmentErrorReason::UnsupportedBinary, "bad={bad}");
    }

    // Size cap: exact cap succeeds, cap + 1 and MAX_FS_ATTACHMENT_BYTES + 1 fail closed.
    let exact_len = b"# Hello workspace\n".len();
    let exact = read_attachment(
        &scope,
        &AttachmentReadParams {
            source_id: ATTACHMENT_SOURCE_FILES.into(),
            item_id: "README.md".into(),
            max_bytes: Some(exact_len),
        },
    );
    assert!(exact.ok, "exact cap should pass: {:?}", exact.error);
    let (code, reason, _) = read_err(&scope, "README.md", Some(exact_len - 1));
    assert_eq!((code, reason), (AttachmentErrorCode::TooLarge, FsAttachmentErrorReason::TooLarge));

    write_file(&ws.path().join("huge.txt"), &vec![b'a'; MAX_FS_ATTACHMENT_BYTES + 1]);
    let (code, reason, _) = read_err(&scope, "huge.txt", None);
    assert_eq!((code, reason), (AttachmentErrorCode::TooLarge, FsAttachmentErrorReason::TooLarge));

    // SafeFs jail_roots mismatch fails closed when root_dir is broader than jail_roots;
    // when root_dir falls within jail_roots (or defaults to it), in-jail files succeed.
    let broader_than_jail = FsAttachmentScope {
        enabled: true,
        root_dir: Some(ws.path().to_path_buf()),
        safe_fs: Some(SafeFs {
            jail_roots: vec![ws.path().join("src")],
            ..SafeFs::default()
        }),
        host_cwd: None,
    };
    let (code, reason, _) = read_err(&broader_than_jail, "README.md", None);
    assert_eq!((code, reason), (AttachmentErrorCode::Forbidden, FsAttachmentErrorReason::OutsideWorkspace));
    let (code, reason, _) = read_err(&broader_than_jail, "src/main.rs", None);
    assert_eq!((code, reason), (AttachmentErrorCode::Forbidden, FsAttachmentErrorReason::OutsideWorkspace));

    let in_jail = FsAttachmentScope {
        enabled: true,
        root_dir: None,
        safe_fs: Some(SafeFs {
            jail_roots: vec![ws.path().join("src")],
            ..SafeFs::default()
        }),
        host_cwd: Some(ws.path().to_path_buf()),
    };
    assert!(
        read_attachment(
            &in_jail,
            &AttachmentReadParams {
                source_id: ATTACHMENT_SOURCE_FILES.into(),
                item_id: "main.rs".into(),
                max_bytes: None,
            },
        )
        .ok
    );
    let (code, reason, _) = read_err(&in_jail, &abs_inside.to_string_lossy(), None);
    assert_eq!((code, reason), (AttachmentErrorCode::Forbidden, FsAttachmentErrorReason::OutsideWorkspace));

    // Disabled scope and unknown source_id.
    let mut disabled = scope.clone();
    disabled.enabled = false;
    let (code, reason, _) = read_err(&disabled, "README.md", None);
    assert_eq!((code, reason), (AttachmentErrorCode::Disabled, FsAttachmentErrorReason::Disabled));

    let unknown = read_attachment(
        &scope,
        &AttachmentReadParams {
            source_id: "other".into(),
            item_id: "README.md".into(),
            max_bytes: None,
        },
    );
    assert!(!unknown.ok);
    assert_eq!(unknown.error.unwrap().reason, FsAttachmentErrorReason::UnknownSource);
}

#[test]
fn upload_validates_filename_secrets_size_encoding_and_binary_bytes() {
    let ws = tempfile::tempdir().expect("tempdir");
    let scope = FsAttachmentScope::for_root(ws.path());

    let ok_txt = upload_attachment(
        &scope,
        &AttachmentUploadParams {
            source_id: ATTACHMENT_SOURCE_FILES.into(),
            filename: "notes.md".into(),
            mime_type: Some("text/markdown".into()),
            data_base64: B64.encode(b"hello upload"),
            max_bytes: None,
        },
    );
    assert!(ok_txt.ok, "text upload failed: {:?}", ok_txt.error);
    let att = ok_txt.attachment.unwrap();
    assert_eq!(att.filename, "notes.md");
    assert_eq!(att.size_bytes, 12);

    let ok_png = upload_attachment(
        &scope,
        &AttachmentUploadParams {
            source_id: ATTACHMENT_SOURCE_FILES.into(),
            filename: "shot.png".into(),
            mime_type: Some("image/png".into()),
            data_base64: B64.encode(TINY_PNG),
            max_bytes: None,
        },
    );
    assert!(ok_png.ok, "png upload failed: {:?}", ok_png.error);
    assert_eq!(ok_png.attachment.unwrap().mime_type, "image/png");

    let check_reject = |filename: &str,
                        data_base64: String,
                        max_bytes: Option<usize>,
                        want_code: AttachmentErrorCode,
                        want_reason: FsAttachmentErrorReason| {
        let r = upload_attachment(
            &scope,
            &AttachmentUploadParams {
                source_id: ATTACHMENT_SOURCE_FILES.into(),
                filename: filename.into(),
                mime_type: None,
                data_base64,
                max_bytes,
            },
        );
        assert!(!r.ok, "expected upload rejection for {filename:?}");
        let e = r.error.unwrap();
        assert_eq!((e.code, e.reason), (want_code, want_reason), "filename={filename:?} msg={}", e.message);
    };

    for secret in [".env", ".env.local", "id_rsa", "server.pem", "tls.key", "api.token", "credentials.json"] {
        check_reject(
            secret,
            B64.encode(b"secret"),
            None,
            AttachmentErrorCode::Forbidden,
            FsAttachmentErrorReason::SensitiveFile,
        );
    }
    check_reject(
        "../evil.txt",
        B64.encode(b"x"),
        None,
        AttachmentErrorCode::Forbidden,
        FsAttachmentErrorReason::PathTraversal,
    );
    check_reject(
        "sub/file.txt",
        B64.encode(b"x"),
        None,
        AttachmentErrorCode::InvalidRequest,
        FsAttachmentErrorReason::InvalidPath,
    );
    check_reject(
        "empty.txt",
        B64.encode(b""),
        None,
        AttachmentErrorCode::InvalidRequest,
        FsAttachmentErrorReason::EmptyFile,
    );
    check_reject(
        "big.txt",
        B64.encode(b"123456"),
        Some(5),
        AttachmentErrorCode::TooLarge,
        FsAttachmentErrorReason::TooLarge,
    );
    check_reject(
        "bad.txt",
        "!!!not-base64!!!".into(),
        None,
        AttachmentErrorCode::InvalidRequest,
        FsAttachmentErrorReason::InvalidEncoding,
    );
    check_reject(
        "nul.bin",
        B64.encode(b"a\0b"),
        None,
        AttachmentErrorCode::UnsupportedMediaType,
        FsAttachmentErrorReason::UnsupportedBinary,
    );
    check_reject(
        "utf8.txt",
        B64.encode([0xff, 0xfe]),
        None,
        AttachmentErrorCode::UnsupportedMediaType,
        FsAttachmentErrorReason::UnsupportedBinary,
    );
}

fn resolve_fs_bin_path() -> PathBuf {
    impromptu_fs::find_fs_bin()
        .or_else(|| option_env!("CARGO_BIN_EXE_impromptu-fs").map(PathBuf::from))
        .expect("impromptu-fs binary must be discoverable")
}

async fn rpc_call(
    stdin: &mut tokio::process::ChildStdin,
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let line = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .unwrap();
    stdin.write_all(line.as_bytes()).await.unwrap();
    stdin.write_all(b"\n").await.unwrap();
    stdin.flush().await.unwrap();
    while let Some(raw) = lines.next_line().await.unwrap() {
        let msg: Value = serde_json::from_str(&raw).expect("valid JSON line");
        if msg.get("id").and_then(Value::as_u64) == Some(id) {
            return msg;
        }
    }
    panic!("EOF waiting for response to {method} (id={id})");
}

#[tokio::test]
async fn live_fs_binary_serves_attachment_rpcs_and_honors_hello_and_config_reload() {
    let (ws, _outside) = seed_workspace();
    let cfg_dir = tempfile::tempdir().expect("cfg tempdir");
    let cfg_path = cfg_dir.path().join("config.toml");
    fs::write(&cfg_path, "[plugins.fs]\nenabled = true\n").unwrap();

    let mut child = tokio::process::Command::new(resolve_fs_bin_path())
        .arg("--config")
        .arg(&cfg_path)
        .env_remove("IMP_FS_ROOT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-fs");
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    // Fails closed before plugin/hello completes.
    let pre = rpc_call(
        &mut stdin,
        &mut lines,
        1,
        METHOD_ATTACHMENTS_LIST,
        json!({ "source_id": "files" }),
    )
    .await;
    assert_eq!(pre["result"]["ok"], false, "pre-hello must fail closed: {pre}");
    assert_eq!(pre["result"]["error"]["code"], "disabled");

    // Handshake with host.cwd pointing at the seeded workspace.
    let hello = rpc_call(
        &mut stdin,
        &mut lines,
        2,
        "plugin/hello",
        json!({
            "rpc_version": impromptu_fs::contract::RPC_VERSION,
            "host_version": "0.4.0",
            "granted": ["tools", "events.emit"],
            "host": { "cwd": ws.path() },
        }),
    )
    .await;
    assert!(hello.get("result").is_some(), "hello failed: {hello}");

    // List, read, and upload over live NDJSON.
    let listed = rpc_call(
        &mut stdin,
        &mut lines,
        3,
        METHOD_ATTACHMENTS_LIST,
        json!({ "source_id": "files" }),
    )
    .await;
    assert_eq!(listed["result"]["ok"], true, "list failed: {listed}");
    let items = listed["result"]["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["id"] == "README.md"));
    assert!(!items.iter().any(|i| i["id"] == ".env"));

    let read_ok = rpc_call(
        &mut stdin,
        &mut lines,
        4,
        METHOD_ATTACHMENTS_READ,
        json!({ "source_id": "files", "item_id": "README.md" }),
    )
    .await;
    assert_eq!(read_ok["result"]["ok"], true, "read failed: {read_ok}");
    assert_eq!(
        B64.decode(read_ok["result"]["attachment"]["data_base64"].as_str().unwrap()).unwrap(),
        b"# Hello workspace\n"
    );

    let read_secret = rpc_call(
        &mut stdin,
        &mut lines,
        5,
        METHOD_ATTACHMENTS_READ,
        json!({ "source_id": "files", "item_id": ".env" }),
    )
    .await;
    assert_eq!(read_secret["result"]["ok"], false);
    assert_eq!(read_secret["result"]["error"]["reason"], "sensitive_file");

    let uploaded = rpc_call(
        &mut stdin,
        &mut lines,
        6,
        METHOD_ATTACHMENTS_UPLOAD,
        json!({
            "source_id": "files",
            "filename": "clip.txt",
            "mime_type": "text/plain",
            "data_base64": B64.encode(b"live upload"),
        }),
    )
    .await;
    assert_eq!(uploaded["result"]["ok"], true, "upload failed: {uploaded}");

    // Disabling group `fs` via config/reload immediately rejects attachment RPCs.
    fs::write(&cfg_path, "[plugins.fs]\nenabled = false\n").unwrap();
    let reload = rpc_call(
        &mut stdin,
        &mut lines,
        7,
        "config/reload",
        json!({
            "config": {},
            "group_configs": {
                "fs": { "enabled": false, "config": {} },
            },
        }),
    )
    .await;
    assert!(reload.get("error").is_none(), "config/reload failed: {reload}");

    let after_disable = rpc_call(
        &mut stdin,
        &mut lines,
        8,
        METHOD_ATTACHMENTS_LIST,
        json!({ "source_id": "files" }),
    )
    .await;
    assert_eq!(after_disable["result"]["ok"], false, "expected disabled: {after_disable}");
    assert_eq!(after_disable["result"]["error"]["code"], "disabled");

    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"plugin/shutdown\",\"params\":{}}\n")
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let _ = child.wait().await;
}
