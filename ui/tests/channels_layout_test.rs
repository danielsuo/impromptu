//! Fail-closed CDP skip-code (`77`) contract tests.

use crate::common::run_cdp_python_script_opt;

#[tokio::test]
async fn cdp_skip_exit_77_returns_none_instead_of_false_success() {
    let out = run_cdp_python_script_opt("import sys; sys.exit(77)", &[], false).await;
    assert!(
        out.is_none(),
        "exit(77) with require_cdp=false must map to None so callers skip post-CDP DB assertions"
    );
}

#[tokio::test]
#[should_panic(expected = "IMP_REQUIRE_CDP=1")]
async fn cdp_require_cdp_panics_on_exit_77() {
    let _ = run_cdp_python_script_opt("import sys; sys.exit(77)", &[], true).await;
}
