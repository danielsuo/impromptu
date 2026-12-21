//! Hermetic behavioral tests for `ContainerBackend` and `RemoteSshBackend` (`ReadOperations`).

use impromptu_core::{Func, Input, Output};
use impromptu_turn::ToolCall;
use impromptu_fs::{
    resolve_remote_rel_path, ContainerBackend, Fs, ReadOperations, RemoteSshBackend,
};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

async fn call_tool(tools: &[Func], name: &str, payload: Value) -> Result<Output, String> {
    let f = tools.iter().find(|t| t.name == name).unwrap();
    f.invoke(Input::new(f.name.clone(), impromptu_core::Event::new("tool", payload), 0), None).await
}

fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, body).unwrap();
    let mut perms = fs::metadata(&p).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&p, perms).unwrap();
    p
}

#[test]
fn remote_path_and_config_validation_blocks_traversal_and_option_injection() {
    assert_eq!(resolve_remote_rel_path("/remote/ws", None, "src/lib.rs").unwrap(), "src/lib.rs");
    assert_eq!(
        resolve_remote_rel_path("/remote/ws", None, "/remote/ws/a/b.txt").unwrap(),
        "a/b.txt"
    );
    assert_eq!(
        resolve_remote_rel_path("/remote/ws", Some(Path::new("/local/ws")), "/local/ws/sub/f.rs")
            .unwrap(),
        "sub/f.rs"
    );
    assert!(resolve_remote_rel_path("/remote/ws", None, "../../etc/passwd").is_err());
    assert!(resolve_remote_rel_path("/remote/ws", None, "/etc/passwd").is_err());
    assert!(resolve_remote_rel_path("/remote/ws", None, "bad\0nul").is_err());

    assert!(ContainerBackend::exec("-bad", "/remote/ws").validate().is_err());
    assert!(RemoteSshBackend::new("-oProxyCommand=id", "/remote/ws").validate().is_err());
    for forbidden in [
        ("LocalCommand", "id"),
        ("KnownHostsCommand", "/bin/sh -c id"),
        ("Include", "/tmp/evil_ssh_config"),
        ("ProxyJump", "bastion"),
        ("ForwardAgent", "yes"),
        ("SecurityKeyProvider", "/tmp/evil.so"),
    ] {
        assert!(
            RemoteSshBackend::new("user@host", "/remote/ws")
                .with_extra_option(forbidden.0, forbidden.1)
                .validate()
                .is_err(),
            "expected SSH option '{}' to be rejected",
            forbidden.0
        );
    }
}

#[tokio::test]
async fn fs_tools_with_container_and_ssh_backends_support_full_crud_adversarial_inputs_and_nonexistent_root() {
    let dir = tempfile::tempdir().unwrap();
    let local_ws = dir.path().join("local_ws");
    let fake_remote_fs = dir.path().join("fake_remote_fs");
    let sentinel = dir.path().join("pwned");
    fs::create_dir_all(&local_ws).unwrap();
    fs::create_dir_all(fake_remote_fs.join("src")).unwrap();
    fs::write(
        fake_remote_fs.join("src/hello.rs"),
        "fn main() {\n    println!(\"hello remote\");\n}\n",
    )
    .unwrap();

    // Fake container shim (pure POSIX /bin/sh): validates `exec -i -w <virtual_root> ... sh -c <script>`,
    // maps virtual `/nonexistent/remote/workspace` to `fake_remote_fs`, and executes the POSIX sh script!
    let virtual_root = "/nonexistent/remote/workspace";
    let fake_docker = write_exec_script(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
if [ "$1" != "exec" ] || [ "$2" != "-i" ] || [ "$3" != "-w" ] || [ "$4" != "{virtual_root}" ]; then
  echo "unexpected docker argv: $*" >&2
  exit 2
fi
shift 5
if [ "$1" != "sh" ] || [ "$2" != "-c" ]; then
  echo "expected sh -c, got: $*" >&2
  exit 2
fi
cd "{real_root}" && exec sh -c "$3"
"#,
            virtual_root = virtual_root,
            real_root = fake_remote_fs.display(),
        ),
    );

    let container = ContainerBackend::exec("fs_ctr_1", virtual_root)
        .with_runtime_bin(fake_docker.to_str().unwrap());
    let ts = Fs::in_dir(&local_ws).with_backend(Arc::new(container)).tools();

    // 1. read_file on workspace-relative path when virtual remote root does NOT exist locally.
    let read_out = call_tool(&ts, "read_file", json!({"file_path": "src/hello.rs"}))
        .await
        .unwrap();
    assert!(read_out.as_text().unwrap_or_default().contains("hello remote"));

    // 2. edit_file with adversarial shell metacharacters in new_string -> zero shell injection!
    let adv_str = format!("$(touch {}) `id` '; rm -rf /; '", sentinel.display());
    let edit_out = call_tool(
        &ts,
        "edit_file",
        json!({
            "file_path": "src/hello.rs",
            "mode": "replace",
            "old_string": "hello remote",
            "new_string": adv_str,
        }),
    )
    .await
    .unwrap();
    assert!(edit_out.as_text().unwrap_or_default().contains("Updated src/hello.rs"));
    assert!(!sentinel.exists(), "shell metacharacters in edit payload MUST NOT execute!");

    // 3. glob & grep through ContainerBackend.
    let glob_out = call_tool(&ts, "glob", json!({"pattern": "*.rs", "path": "src"}))
        .await
        .unwrap();
    assert!(glob_out.as_text().unwrap_or_default().contains("hello.rs"));

    let grep_out = call_tool(&ts, "grep", json!({"pattern": "rm -rf", "path": "src"}))
        .await
        .unwrap();
    assert!(grep_out.as_text().unwrap_or_default().contains("hello.rs:2:"));

    // [P1 #2] grep on a non-existent directory MUST return Err, not silently swallow cd exit 1.
    assert!(
        call_tool(&ts, "grep", json!({"pattern": "anything", "path": "does_not_exist"}))
            .await
            .is_err(),
        "grep on non-existent remote directory must fail loudly"
    );

    // [P1 #3] Large remote file enforces canonical byte-limit & 2000-char line truncation + next_offset.
    let mut big_body = String::new();
    for i in 0..400 {
        big_body.push_str(&format!("line-{i:04}: {}\n", "x".repeat(250)));
    }
    fs::write(fake_remote_fs.join("src/big.txt"), &big_body).unwrap();
    let big_read = call_tool(&ts, "read_file", json!({"file_path": "src/big.txt"}))
        .await
        .unwrap()
        .as_text()
        .map(str::to_string)
        .unwrap_or_default();
    assert!(
        big_read.contains("truncated by byte limit") && big_read.contains("next_offset="),
        "expected canonical format_text_content byte truncation & next_offset, got len={}",
        big_read.len()
    );

    // [P1 #4] mode="create" must NOT clobber a dangling symlink.
    std::os::unix::fs::symlink(
        fake_remote_fs.join("src/nonexistent_target"),
        fake_remote_fs.join("src/dangling.txt"),
    )
    .unwrap();
    assert!(
        call_tool(
            &ts,
            "edit_file",
            json!({"file_path": "src/dangling.txt", "mode": "create", "new_string": "clobber"})
        )
        .await
        .is_err(),
        "mode=create must refuse to overwrite a dangling symlink"
    );

    // 4. Read-only container refuses edit_file in BOTH would_refuse and runtime.
    let ro_container = ContainerBackend::exec("fs_ctr_ro", virtual_root)
        .with_runtime_bin(fake_docker.to_str().unwrap())
        .with_read_only(true);
    let ro_refusal = ro_container
        .would_refuse(&ToolCall {
            id: "c1".into(),
            name: "edit_file".into(),
            args: json!({"file_path": "src/hello.rs", "new_string": "x"}),
            signature: None,
        })
        .await;
    assert!(ro_refusal.refused, "read_only container must refuse edit_file in would_refuse");

    let ro_ts = Fs::in_dir(&local_ws).with_backend(Arc::new(ro_container)).tools();
    assert!(call_tool(
        &ro_ts,
        "edit_file",
        json!({
            "file_path": "src/hello.rs",
            "mode": "create",
            "new_string": "nope"
        }),
    )
    .await
    .is_err());

    // 5. Fake SSH shim (pure POSIX /bin/sh) verifying `-T`, `BatchMode=yes`, `--`, destination,
    //    and executing the remote command inside `fake_remote_fs`.
    let fake_ssh = write_exec_script(
        dir.path(),
        "fake-ssh",
        &format!(
            r#"#!/bin/sh
if [ "$1" != "-T" ]; then echo "missing -T" >&2; exit 2; fi
found_bm=0
while [ "$#" -gt 0 ]; do
  if [ "$1" = "BatchMode=yes" ]; then found_bm=1; fi
  if [ "$1" = "--" ]; then shift; break; fi
  shift
done
if [ "$found_bm" -ne 1 ]; then echo "missing BatchMode=yes" >&2; exit 2; fi
if [ "$1" != "dev@remote.host" ]; then echo "unexpected dest: $1" >&2; exit 2; fi
# Rewrite virtual remote root prefix to fake_remote_fs and execute cleanly.
cmd=$(printf '%s' "$2" | sed "s|cd '{virtual_root}' && ||")
cd "{real_root}" && exec sh -c "$cmd"
"#,
            virtual_root = virtual_root,
            real_root = fake_remote_fs.display(),
        ),
    );
    let ssh_backend = RemoteSshBackend::new("dev@remote.host", virtual_root)
        .with_ssh_bin(fake_ssh.to_str().unwrap());
    let ssh_ts = Fs::in_dir(&local_ws).with_backend(Arc::new(ssh_backend)).tools();

    let created = call_tool(
        &ssh_ts,
        "edit_file",
        json!({
            "file_path": "src/new_via_ssh.txt",
            "mode": "create",
            "new_string": "created over ssh\nline 2\n"
        }),
    )
    .await
    .unwrap();
    assert!(created.as_text().unwrap_or_default().contains("Created src/new_via_ssh.txt"));

    let ssh_read = call_tool(&ssh_ts, "read_file", json!({"file_path": "src/new_via_ssh.txt"}))
        .await
        .unwrap();
    assert!(ssh_read.as_text().unwrap_or_default().contains("created over ssh"));
}
