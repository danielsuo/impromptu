#ifndef IMPROMPTU_MOBILE_H  // NOLINT(build/header_guard)
#define IMPROMPTU_MOBILE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Resolves the deterministic Three-Tier mobile UI rendering plan
 * (`tier1_declarative` / `ac_move_timeline_inspector` / `web_host_required_card`
 * / `tier2_frame` / `tier3_module`) for a `MobileRenderRequest` JSON object.
 * Returns `{ "ok": true, "plan": ... }` or `{ "ok": false, "error": "..." }`.
 * Free with `imp_mobile_string_free`.
 */
char *imp_mobile_resolve_ui_fallback(const char *request_json);

/*
 * Starts an isolated, 100% offline embedded Impromptu demo server bound to
 * 127.0.0.1:0 over a writable copy of the bundled demo.sqlite Store and the
 * active content-hashed UI bundle directory.
 *
 * `config_json` is a NUL-terminated UTF-8 JSON object:
 *   {
 *     "bundled_db_path": "<path to read-only bundled demo.sqlite>",
 *     "app_support_dir": "<path to writable Application Support directory>",
 *     "app_version": "0.0.1",
 *     "ui_assets_root": "<optional path to active UI bundle directory or current symlink>"
 *   }
 *
 * Returns a heap-allocated NUL-terminated UTF-8 JSON object (free with
 * `imp_mobile_string_free`):
 *   {
 *     "ok": true,
 *     "handle_id": 1,
 *     "base_url": "http://127.0.0.1:<port>",
 *     "port": <port>,
 *     "auth_token": "<64-hex per-boot loopback secret>",
 *     "cookie_name": "imp_ui_auth",
 *     "ui_version": "<active ui_version>",
 *     "store_path": "<app_support_dir>/demo/store.db",
 *     "store_action": "copied_initial" | "copied_updated" | "reused_existing"
 *   }
 * or `{ "ok": false, "error": "<message>" }`. Never unwinds across FFI.
 */
char *imp_mobile_demo_start(const char *config_json);

/*
 * Atomically resets `<app_support_dir>/demo/store.db` (and any `-wal`/`-shm`
 * sidecars) from the read-only bundled `demo.sqlite` and restarts the embedded
 * loopback server for `handle_id`, returning the updated session JSON.
 */
char *imp_mobile_demo_reset(uint64_t handle_id);

/*
 * Returns the live status JSON for `handle_id` without modifying the Store.
 */
char *imp_mobile_demo_status(uint64_t handle_id);

/*
 * Stops and releases the embedded demo server for `handle_id`.
 * Returns `{ "ok": true, "stopped": true|false }`.
 */
char *imp_mobile_demo_stop(uint64_t handle_id);

/*
 * Frees a NUL-terminated string previously returned by any `imp_mobile_*` call.
 * Passing NULL is a safe no-op.
 */
void imp_mobile_string_free(char *ptr);

#ifdef __cplusplus
}
#endif

#endif  // IMPROMPTU_MOBILE_H  // NOLINT(build/header_guard)
