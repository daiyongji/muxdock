use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn manager_local_directory_rejects_missing_relative_and_regular_file_without_creation() -> TestResult
{
    let root = tempfile::tempdir()?;
    let missing = root.path().join("missing");
    let file = root.path().join("ordinary-file");
    fs::write(&file, b"unchanged")?;
    assert!(VerifiedLocalDirectory::capture(Path::new("relative-path")).is_err());
    assert!(VerifiedLocalDirectory::capture(&missing).is_err());
    assert!(VerifiedLocalDirectory::capture(&file).is_err());
    assert!(!missing.exists());
    assert_eq!(fs::read(&file)?, b"unchanged");
    Ok(())
}

#[test]
fn manager_local_directory_dot_alias_preserves_object_and_exact_canonical_name() -> TestResult {
    let root = tempfile::tempdir()?;
    let directory = root.path().join("directory 中文 space");
    fs::create_dir(&directory)?;
    let original = VerifiedLocalDirectory::capture(&directory)?;
    let alias = VerifiedLocalDirectory::capture(&directory.join("."))?;
    assert_eq!(original.identity().object, alias.identity().object);
    assert!(same_claimed_directory_name(
        &original.identity().canonical_at_claim,
        &alias.identity().canonical_at_claim
    )?);
    assert!(Path::new(&original.identity().canonical_at_claim).is_absolute());
    original.revalidate()?;
    alias.revalidate()?;
    Ok(())
}

#[test]
fn manager_local_directory_rename_and_recreation_do_not_migrate_old_identity() -> TestResult {
    let root = tempfile::tempdir()?;
    let original_path = root.path().join("original");
    let moved_path = root.path().join("renamed");
    fs::create_dir(&original_path)?;
    let original = VerifiedLocalDirectory::capture(&original_path)?;
    let saved = original.identity().clone();
    // Both fixed paths are direct children of this owned temporary root.
    assert!(original_path.starts_with(root.path()) && moved_path.starts_with(root.path()));
    fs::rename(&original_path, &moved_path)?;
    assert!(original.revalidate().is_err());
    let moved = VerifiedLocalDirectory::capture(&moved_path)?;
    assert_eq!(moved.identity().object, saved.object);
    assert!(!same_claimed_directory_name(
        &saved.canonical_at_claim,
        &moved.identity().canonical_at_claim
    )?);
    fs::create_dir(&original_path)?;
    let replacement = VerifiedLocalDirectory::capture(&original_path)?;
    assert_ne!(replacement.identity().object, saved.object);
    assert!(same_claimed_directory_name(
        &saved.canonical_at_claim,
        &replacement.identity().canonical_at_claim
    )?);
    assert!(original.revalidate().is_err());
    assert_eq!(original.identity(), &saved);
    moved.revalidate()?;
    replacement.revalidate()?;
    Ok(())
}

#[test]
fn manager_local_directory_other_writes_remain_possible_while_handle_is_held() -> TestResult {
    let root = tempfile::tempdir()?;
    let observed = VerifiedLocalDirectory::capture(root.path())?;
    let saved = observed.identity().clone();
    let file = root.path().join("independent-write");
    fs::write(&file, b"directory identity is not write isolation")?;
    observed.revalidate()?;
    assert_eq!(observed.identity(), &saved);
    assert_eq!(
        fs::read(file)?,
        b"directory identity is not write isolation"
    );
    Ok(())
}

#[test]
fn manager_local_directory_alias_retarget_to_another_object_is_rejected() -> TestResult {
    let root = tempfile::tempdir()?;
    let first = root.path().join("first");
    let second = root.path().join("second");
    let alias = root.path().join("alias");
    fs::create_dir(&first)?;
    fs::create_dir(&second)?;
    create_alias(&first, &alias)?;
    let observed = VerifiedLocalDirectory::capture(&alias)?;
    let saved = observed.identity().clone();
    assert_eq!(
        saved.object,
        VerifiedLocalDirectory::capture(&first)?.identity().object
    );
    remove_alias(&alias)?;
    create_alias(&second, &alias)?;
    assert!(observed.revalidate().is_err());
    let replacement = VerifiedLocalDirectory::capture(&alias)?;
    assert_ne!(replacement.identity().object, saved.object);
    assert_eq!(observed.identity(), &saved);
    remove_alias(&alias)?;
    Ok(())
}

#[test]
fn manager_local_directory_alias_repointed_to_renamed_same_object_keeps_old_name_blocked()
-> TestResult {
    let root = tempfile::tempdir()?;
    let first = root.path().join("first");
    let moved = root.path().join("moved");
    let alias = root.path().join("alias");
    fs::create_dir(&first)?;
    create_alias(&first, &alias)?;
    let observed = VerifiedLocalDirectory::capture(&alias)?;
    let saved = observed.identity().clone();
    assert!(first.starts_with(root.path()) && moved.starts_with(root.path()));
    fs::rename(&first, &moved)?;
    remove_alias(&alias)?;
    create_alias(&moved, &alias)?;
    let recaptured = VerifiedLocalDirectory::capture(&alias)?;
    assert_eq!(recaptured.identity().object, saved.object);
    assert!(observed.revalidate().is_err());
    assert_eq!(observed.identity(), &saved);
    assert!(!same_claimed_directory_name(
        &saved.canonical_at_claim,
        &recaptured.identity().canonical_at_claim
    )?);
    remove_alias(&alias)?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_local_directory_windows_case_alias_uses_object_and_native_ordinal_comparison()
-> TestResult {
    let root = tempfile::tempdir()?;
    let mixed = root.path().join("MixedDirectoryCase");
    fs::create_dir(&mixed)?;
    let first = VerifiedLocalDirectory::capture(&mixed)?;
    let lower = VerifiedLocalDirectory::capture(&root.path().join("mixeddirectorycase"))?;
    assert_eq!(first.identity().object, lower.identity().object);
    assert!(same_claimed_directory_name(
        &first.identity().canonical_at_claim,
        &lower.identity().canonical_at_claim
    )?);
    assert!(same_claimed_directory_name(
        r"\\?\C:\Fixture\Alpha",
        r"\\?\c:\fixture\alpha"
    )?);
    assert!(!same_claimed_directory_name(
        r"\\?\C:\Fixture\Alpha",
        r"\\?\C:\Fixture\Alphabet"
    )?);
    first.revalidate()?;
    lower.revalidate()?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn manager_local_directory_unix_claim_names_remain_exact() -> TestResult {
    assert!(!same_claimed_directory_name(
        "/fixture/Mixed",
        "/fixture/mixed"
    )?);
    assert!(same_claimed_directory_name(
        "/fixture/中文",
        "/fixture/中文"
    )?);
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_local_directory_windows_unrepresentable_name_has_no_lossy_identity() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    let mut units: Vec<_> = r"\\?\C:\fixture\".encode_utf16().collect();
    units.push(0xd800);
    assert!(exact_name(&PathBuf::from(OsString::from_wide(&units))).is_err());
}

#[cfg(unix)]
#[test]
fn manager_local_directory_unix_unrepresentable_name_has_no_lossy_identity() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    assert!(exact_name(Path::new(OsStr::from_bytes(b"/fixture/\xff"))).is_err());
}

#[test]
fn manager_local_directory_name_reservation_rejects_invalid_names() {
    assert!(same_claimed_directory_name("", "/fixture").is_err());
    assert!(same_claimed_directory_name("/fixture", "/fixture\0tail").is_err());
}

#[cfg(unix)]
pub fn create_alias(target: &Path, alias: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, alias)
}
#[cfg(unix)]
pub fn remove_alias(alias: &Path) -> io::Result<()> {
    fs::remove_file(alias)
}
#[cfg(windows)]
pub fn remove_alias(alias: &Path) -> io::Result<()> {
    fs::remove_dir(alias)
}

#[cfg(windows)]
pub fn create_alias(target: &Path, alias: &Path) -> io::Result<()> {
    use std::io::Read;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    struct Owned(Child);
    impl Drop for Owned {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }
    fn quote(path: &Path) -> io::Result<String> {
        Ok(format!("'{}'", exact_name(path)?.replace('\'', "''")))
    }
    // A directory junction needs no symlink privilege or global Developer Mode.
    // The one command only creates this fixture's explicitly quoted alias.
    let powershell = PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("SystemRoot unavailable"))?,
    )
    .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let script = format!(
        "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path {} -Value {} | Out-Null",
        quote(alias)?,
        quote(target)?
    );
    let mut command = Command::new(powershell);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    crate::configure_background_command(&mut command);
    let mut child = Owned(command.spawn()?);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.0.try_wait()? {
            if status.success() {
                return Ok(());
            }
            let mut error = String::new();
            if let Some(stderr) = child.0.stderr.take() {
                stderr.take(8192).read_to_string(&mut error)?;
            }
            return Err(io::Error::other(format!(
                "owned junction fixture failed: {error}"
            )));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other("owned junction fixture timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
