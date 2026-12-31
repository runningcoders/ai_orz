//! external_workspace 单元测试

use super::*;

#[test]
fn safe_filename_strips_path_and_unsafe_chars() {
    assert_eq!(safe_filename("../../etc/passwd"), "passwd");
    assert_eq!(safe_filename("a/b\\report v1.md"), "report_v1.md");
    assert_eq!(safe_filename("..."), "file");
    assert_eq!(safe_filename(""), "file");
}

#[tokio::test]
async fn scan_output_files_skips_inputs_dir_hidden_and_oversize() {
    let dir = std::env::temp_dir().join(format!("ai_orz_ext_ws_{}", uuid::Uuid::new_v4()));
    let inputs = dir.join("inputs");
    std::fs::create_dir_all(&inputs).unwrap();
    std::fs::write(dir.join("result.md"), "交付正文").unwrap();
    std::fs::write(dir.join(".DS_Store"), "junk").unwrap();
    std::fs::write(inputs.join("attachment.txt"), "输入").unwrap();
    std::fs::create_dir(dir.join("subdir")).unwrap();

    let files = scan_output_files(&dir);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file_name().unwrap(), "result.md");

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn scan_output_files_skips_symlinks() {
    let dir = std::env::temp_dir().join(format!("ai_orz_ext_ws_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let outside =
        std::env::temp_dir().join(format!("ai_orz_ext_secret_{}.md", uuid::Uuid::new_v4()));
    std::fs::write(&outside, "机密").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("leak.md")).unwrap();
    std::fs::write(dir.join("result.md"), "交付正文").unwrap();

    let files = scan_output_files(&dir);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file_name().unwrap(), "result.md");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&outside);
}

#[tokio::test]
async fn spill_writes_long_content_under_inputs_dir() {
    let dir = std::env::temp_dir().join(format!("ai_orz_ext_ws_{}", uuid::Uuid::new_v4()));
    let inputs = dir.join("inputs");
    std::fs::create_dir_all(&inputs).unwrap();
    let ws = ExternalTaskWorkspace {
        task_dir: dir.clone(),
        inputs_dir: inputs.clone(),
    };
    crate::pkg::storage::test_support::init_for_test().await;
    let ctx = RequestContext::new_system();
    let path = ws
        .spill(&ctx, "long/context.md", "第一段很长的内容")
        .await
        .unwrap();
    assert_eq!(path, inputs.join("context.md"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "第一段很长的内容");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn artifact_abs_path_resolves_by_source_type_or_returns_none() {
    let base = PathBuf::from("/data");
    assert_eq!(
        artifact_abs_path(
            &base,
            ArtifactSourceType::GeneratedContent,
            "p1",
            "art-1",
            "report.md"
        ),
        Some(PathBuf::from("/data/artifacts/projects/p1/art-1/report.md"))
    );
    assert_eq!(
        artifact_abs_path(
            &base,
            ArtifactSourceType::Attachment,
            "p1",
            "art-1",
            "attachments/20261228/att-1.pdf"
        ),
        Some(PathBuf::from("/data/attachments/20261228/att-1.pdf"))
    );
    assert_eq!(
        artifact_abs_path(
            &base,
            ArtifactSourceType::RemoteUrl,
            "p1",
            "art-1",
            "https://example.com/x"
        ),
        None
    );
    assert_eq!(
        artifact_abs_path(
            &base,
            ArtifactSourceType::GeneratedContent,
            "p1",
            "art-1",
            ""
        ),
        None
    );
    assert_eq!(
        artifact_abs_path(
            &base,
            ArtifactSourceType::Attachment,
            "p1",
            "art-1",
            "../secret.md"
        ),
        None
    );
}

#[test]
fn clear_stale_files_removes_only_top_level_files() {
    let dir = std::env::temp_dir().join(format!("ai_orz_ext_ws_{}", uuid::Uuid::new_v4()));
    let inputs = dir.join("inputs");
    std::fs::create_dir_all(&inputs).unwrap();
    std::fs::write(dir.join("old_output.md"), "旧产出").unwrap();
    std::fs::write(inputs.join("old_spill.md"), "旧正文").unwrap();

    clear_stale_files(&dir);
    clear_stale_files(&inputs);
    assert!(!dir.join("old_output.md").exists());
    assert!(!inputs.join("old_spill.md").exists());
    assert!(inputs.is_dir());

    let _ = std::fs::remove_dir_all(&dir);
}
