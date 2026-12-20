//! Comprehensive unit tests for Capability Seams and Middlewares.

use super::*;
use nuo_protocol::execution::ExecutionEnvironment;

use std::path::PathBuf;

#[tokio::test]
async fn in_memory_fs_roundtrip() {
    let env = InMemoryExecutionEnvironment::new("/virtual/workspace");
    let fs = env.fs();

    let test_file = PathBuf::from("/virtual/workspace/src/main.rs");
    assert!(!fs.exists(&test_file).await);

    fs.write(&test_file, b"fn main() { println!(\"hello\"); }")
        .await
        .unwrap();
    assert!(fs.exists(&test_file).await);
    assert!(fs.is_file(&test_file).await);
    assert!(!fs.is_dir(&test_file).await);

    let content = fs.read_to_string(&test_file).await.unwrap();
    assert_eq!(content, "fn main() { println!(\"hello\"); }");

    let meta = fs.metadata(&test_file).await.unwrap();
    assert_eq!(meta.len, content.len() as u64);
    assert!(meta.is_file);

    let entries = fs
        .list_dir(&PathBuf::from("/virtual/workspace/src"))
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "main.rs");
    assert_eq!(entries[0].size_bytes, content.len() as u64);

    fs.remove_file(&test_file).await.unwrap();
    assert!(!fs.exists(&test_file).await);
}

#[tokio::test]
async fn mock_process_subagent_scripted_response() {
    let env = InMemoryExecutionEnvironment::new("/virtual/workspace");
    let subagent = env.process_runner();

    subagent
        .register(
            "cargo build",
            nuo_protocol::execution::ProcessOutput {
                exit_code: Some(0),
                stdout: b"Compiling nuo v0.1.0\nFinished dev target(s)".to_vec(),
                stderr: Vec::new(),
                timed_out: false,
            },
        )
        .await;

    let out = env
        .process()
        .exec(
            "cargo build",
            &PathBuf::from("/virtual/workspace"),
            None,
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();

    assert!(out.is_success());
    assert_eq!(out.exit_code, Some(0));
    assert!(out.stdout_lossy().contains("Compiling nuo"));
}
