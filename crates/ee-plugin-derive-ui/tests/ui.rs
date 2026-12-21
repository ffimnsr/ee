//! Compile-fail UI tests for the `#[plugin]` attribute macro.
//!
//! trybuild copies the test package's dependencies into its scratch project.
//! Keeping this crate depend only on `ee-plugin-derive` avoids compiling
//! unrelated workspace crates on a cold `target/tests/trybuild` build.

#[test]
fn derive_rejects_impl_without_apply() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/missing_apply.rs");
}
