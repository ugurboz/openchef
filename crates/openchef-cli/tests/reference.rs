//! The documentation site's CLI reference matches the command tree (D-076).
//! `OPENCHEF_BLESS=1 cargo test -p openchef --test reference` rewrites the page.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::path::PathBuf;

fn page_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../site/src/content/docs/reference/cli.md")
}

#[test]
fn cli_reference_page_is_current() {
    let generated = openchef_cli::reference_markdown();
    let path = page_path();
    if std::env::var_os("OPENCHEF_BLESS").is_some() {
        std::fs::write(&path, &generated).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        committed == generated,
        "{} is out of date; run `OPENCHEF_BLESS=1 cargo test -p openchef --test reference` \
         and commit the result",
        path.display()
    );
}
