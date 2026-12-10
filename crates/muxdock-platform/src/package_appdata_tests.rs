use super::*;

#[test]
fn plain_path_drops_verbatim_prefixes() {
    assert_eq!(
        plain_path(Path::new(r"\\?\C:\Users\carol\AppData\Local\muxdock")),
        PathBuf::from(r"C:\Users\carol\AppData\Local\muxdock")
    );
    assert_eq!(
        plain_path(Path::new(r"\\?\UNC\homebox\profiles\carol")),
        PathBuf::from(r"\\homebox\profiles\carol")
    );
    assert_eq!(
        plain_path(Path::new(r"C:\Users\carol")),
        PathBuf::from(r"C:\Users\carol")
    );
}

#[cfg(windows)]
fn package() -> Package {
    Package::new(
        "MuxDock.Test_abc123".into(),
        PathBuf::from(r"C:\Users\carol\AppData\Roaming"),
        PathBuf::from(r"C:\Users\carol\AppData\Local"),
    )
}

#[cfg(windows)]
#[test]
fn only_first_level_appdata_folders_are_redirected() {
    let package = package();
    for redirected in [
        r"C:\Users\carol\AppData\Roaming\muxdock",
        r"C:\Users\carol\AppData\Local\muxdock",
        r"c:\users\CAROL\appdata\roaming\MuxDock",
        r"\\?\C:\Users\carol\AppData\Local\muxdock-accept",
        r"C:\Users\carol\AppData\Local\muxdock\",
    ] {
        assert!(package.redirects(Path::new(redirected)), "{redirected}");
    }
    for real in [
        r"C:\Users\carol\AppData\Roaming\muxdock\themes",
        r"C:\Users\carol\AppData\Local\Temp\muxdock-ui-test",
        r"C:\Users\carol\AppData\Roaming",
        r"C:\Users\carol\.muxdock",
        r"D:\work\muxdock",
    ] {
        assert!(!package.redirects(Path::new(real)), "{real}");
    }
}

#[cfg(windows)]
#[test]
fn private_copy_is_the_package_local_cache() {
    let package = package();
    assert_eq!(
        package.private_copy(Path::new(r"C:\Users\carol\AppData\Roaming\muxdock")),
        Some(PathBuf::from(
            r"C:\Users\carol\AppData\Local\Packages\MuxDock.Test_abc123\LocalCache\Roaming\muxdock"
        ))
    );
    assert_eq!(
        package.private_copy(Path::new(r"\\?\C:\Users\carol\AppData\Local\muxdock")),
        Some(PathBuf::from(
            r"C:\Users\carol\AppData\Local\Packages\MuxDock.Test_abc123\LocalCache\Local\muxdock"
        ))
    );
    assert_eq!(
        package.private_copy(Path::new(r"C:\Users\carol\AppData\Roaming\muxdock\themes")),
        None
    );
}

#[cfg(windows)]
#[test]
fn outside_mkdir_gets_the_folder_only_through_the_environment() {
    let dir = Path::new(r"\\?\C:\Users\carol\AppData\Local\muxdock");
    let command = outside_mkdir_command(dir);
    assert!(
        Path::new(command.get_program())
            .to_string_lossy()
            .to_lowercase()
            .ends_with(r"\system32\cmd.exe")
    );
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(args, [std::ffi::OsStr::new(MKDIR_ARGS)]);
    let env: Vec<_> = command.get_envs().collect();
    assert_eq!(
        env,
        [(
            std::ffi::OsStr::new(DIR_ENV),
            Some(std::ffi::OsStr::new(
                r"C:\Users\carol\AppData\Local\muxdock"
            ))
        )]
    );
}

#[cfg(windows)]
#[test]
fn outside_mkdir_creates_a_folder_whose_name_has_shell_metacharacters()
-> Result<(), Box<dyn std::error::Error>> {
    let parent = tempfile::tempdir()?;
    let dir = parent.path().join("a b & c %PATH% ^ (x) 名字");
    let status = run_outside_mkdir(&dir)?;
    assert!(status.success(), "{status}");
    assert!(dir.is_dir());
    let names: Vec<_> = std::fs::read_dir(parent.path())?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<_, _>>()?;
    assert_eq!(names, [dir.file_name().unwrap_or_default().to_owned()]);
    // A second mkdir fails, so callers keep `fs::create_dir`'s exclusivity.
    assert!(!run_outside_mkdir(&dir)?.success());
    Ok(())
}

#[test]
fn unpackaged_exclusive_create_matches_create_dir() -> Result<(), Box<dyn std::error::Error>> {
    let parent = tempfile::tempdir()?;
    let dir = parent.path().join("fresh");
    create_dir_exclusive(&dir)?;
    assert!(dir.is_dir());
    let again = create_dir_exclusive(&dir).err().map(|error| error.kind());
    assert_eq!(again, Some(io::ErrorKind::AlreadyExists));
    Ok(())
}
