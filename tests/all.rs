mod isolation_test;
mod lifecycle_test;
mod reentrancy_test;
mod submit_test;
mod support;

#[test]
fn all_test_modules_are_registered_in_single_harness() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let tests_dir = manifest_dir.join("tests");
    let mut files: Vec<String> = std::fs::read_dir(&tests_dir)
        .expect("read tests dir")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                Some(path.file_name()?.to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    files.sort();
    assert_eq!(
        files,
        vec![
            "all.rs",
            "isolation_test.rs",
            "lifecycle_test.rs",
            "reentrancy_test.rs",
            "submit_test.rs",
            "support.rs",
        ]
    );
}
