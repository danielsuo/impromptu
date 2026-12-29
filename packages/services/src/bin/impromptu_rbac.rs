//! Out-of-process `impromptu-rbac` JSON-RPC Store-scope policy plugin enforcing [`Rbac`] on
//! authoritative `store.commit.before` over stdio with zero direct database access.

#![forbid(unsafe_code)]

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    if let Err(err) = impromptu_services::rbac::build_rbac_oop_plugin()
        .serve_stdio()
        .await
    {
        eprintln!("[impromptu-rbac] fatal: {err}");
        std::process::exit(1);
    }
}
