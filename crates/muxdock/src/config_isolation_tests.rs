//! Pure scope selection plus temporary directory sentinels. No global scope,
//! environment mutation, user directories, Agent readers or new_inner startup.
use super::*;
use std::cell::Cell;
use std::fs;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn isolated_config_candidates_never_read_examples_when_scoped_files_are_absent() -> TestResult {
    let directory = tempfile::tempdir()?;
    let config = directory.path().join("isolated-config");
    let cwd = directory.path().join("fixture-cwd");
    let examples = cwd.join("examples");
    fs::create_dir_all(&config)?;
    fs::create_dir_all(&examples)?;
    for file in ["providers.toml", "profiles.toml", "projects.toml"] {
        let example = examples.join(file);
        fs::write(&example, "EXAMPLE_SENTINEL")?;
        let original = (fs::read(&example)?, fs::metadata(&example)?.modified()?);
        let isolated = configuration_candidates(file, Some(&config), Some(&cwd), true);
        assert_eq!(isolated, vec![config.join(file)]);
        assert!(
            isolated
                .iter()
                .find_map(|path| fs::read_to_string(path).ok())
                .is_none()
        );
        let ordinary = configuration_candidates(file, Some(&config), Some(&cwd), false);
        assert_eq!(ordinary, vec![config.join(file), example.clone()]);
        assert_eq!(
            ordinary
                .iter()
                .find_map(|path| fs::read_to_string(path).ok())
                .as_deref(),
            Some("EXAMPLE_SENTINEL")
        );
        fs::write(config.join(file), "SCOPED_SENTINEL")?;
        assert_eq!(
            isolated
                .iter()
                .find_map(|path| fs::read_to_string(path).ok())
                .as_deref(),
            Some("SCOPED_SENTINEL")
        );
        assert_eq!(
            (fs::read(&example)?, fs::metadata(&example)?.modified()?),
            original
        );
    }
    Ok(())
}

#[test]
fn isolated_missing_config_directory_cannot_fall_back_to_cwd_or_implicit_user_paths() {
    let cwd = std::path::Path::new("explicit-test-cwd");
    for file in ["providers.toml", "profiles.toml", "projects.toml"] {
        assert!(configuration_candidates(file, None, Some(cwd), true).is_empty());
        assert_eq!(
            configuration_candidates(file, None, Some(cwd), false),
            vec![cwd.join("examples").join(file)]
        );
    }
    assert_eq!(theme_in_config_directory("light_plus", None), light_plus());
}

#[test]
fn isolated_config_theme_uses_only_explicit_directory_and_rejects_escape_names() -> TestResult {
    let directory = tempfile::tempdir()?;
    let config = directory.path().join("config");
    let themes = config.join("themes");
    fs::create_dir_all(&themes)?;
    fs::write(themes.join("自定主题.toml"), "[colors]\naccent='#ff0000'\n")?;
    let outside = directory.path().join("outside.toml");
    fs::write(&outside, "[colors]\naccent='#00ff00'\n")?;
    let before = (fs::read(&outside)?, fs::metadata(&outside)?.modified()?);
    let custom = theme_in_config_directory("自定主题", Some(&config));
    assert!((custom.accent.r - 1.0).abs() < f32::EPSILON);
    assert!(custom.accent.g.abs() < f32::EPSILON);
    let absolute = directory.path().join("outside");
    for name in [
        "../../outside",
        r"..\..\outside",
        "./自定主题",
        "sub/theme",
        absolute.to_str().ok_or("fixture path")?,
    ] {
        assert_eq!(theme_in_config_directory(name, Some(&config)), dark_plus());
    }
    assert_eq!(
        (fs::read(&outside)?, fs::metadata(&outside)?.modified()?),
        before
    );
    assert_eq!(
        theme_in_config_directory("light_plus", Some(&config)),
        light_plus()
    );
    Ok(())
}

#[test]
fn isolated_session_history_gate_never_constructs_or_calls_native_readers() {
    let calls = Cell::new(0);
    let load = || {
        calls.set(calls.get() + 1);
        Vec::new()
    };
    assert!(session_history_for_scope(true, load).is_empty());
    assert_eq!(calls.get(), 0);
    assert!(session_history_for_scope(false, load).is_empty());
    assert_eq!(calls.get(), 1);
}

#[test]
fn isolated_remote_io_rejects_before_even_attempting_a_nonexistent_process() -> TestResult {
    let directory = tempfile::tempdir()?;
    let missing = directory.path().join("never-created-remote-helper.exe");
    assert!(!missing.exists());
    let calls = Cell::new(0);
    let spawn = || {
        calls.set(calls.get() + 1);
        std::process::Command::new(&missing).output()
    };
    let blocked = remote_io_for_scope(true, spawn);
    assert_eq!(
        blocked
            .err()
            .ok_or("isolated operation must be denied")?
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(calls.get(), 0);
    let normal = remote_io_for_scope(false, spawn)?;
    assert_eq!(
        normal
            .err()
            .ok_or("missing command must fail normally")?
            .kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(fs::read_dir(directory.path())?.count(), 0);
    Ok(())
}

#[test]
fn isolated_explicit_theme_directory_preserves_legal_spaced_file_names() -> TestResult {
    let directory = tempfile::tempdir()?;
    let config = directory.path().join("config");
    let themes = config.join("themes");
    fs::create_dir_all(&themes)?;
    fs::write(
        themes.join(" My Theme .toml"),
        "[colors]\naccent='#ff0000'\n",
    )?;
    let theme = theme_in_config_directory(" My Theme ", Some(&config));
    assert!((theme.accent.r - 1.0).abs() < f32::EPSILON);
    assert!(theme.accent.g.abs() < f32::EPSILON);
    assert_eq!(theme_in_config_directory("   ", Some(&config)), dark_plus());
    Ok(())
}
