use std::sync::Mutex;

use super::*;

#[derive(Clone, Copy, PartialEq)]
enum Mood {
    Fine,
    Locked,
    /// Seals, but what comes out later is something else.
    Forgetful,
}

struct Fake(Mutex<Mood>);

impl Guard for Fake {
    fn seal(&self, plain: &[u8]) -> std::result::Result<Vec<u8>, String> {
        match *self.0.lock().unwrap() {
            Mood::Locked => Err("locked".into()),
            _ => Ok(plain.iter().map(|byte| byte ^ 0x55).collect()),
        }
    }

    fn open(&self, sealed: &[u8], _: Duration) -> std::result::Result<Vec<u8>, Trouble> {
        match *self.0.lock().unwrap() {
            Mood::Locked => Err(Trouble::Later("locked".into())),
            Mood::Forgetful => Err(Trouble::Lost),
            Mood::Fine => Ok(sealed.iter().map(|byte| byte ^ 0x55).collect()),
        }
    }
}

fn fake(mood: Mood) -> Arc<Fake> {
    Arc::new(Fake(Mutex::new(mood)))
}

fn secret(path: &Path, guard: &Arc<Fake>) -> Secret {
    Secret::with(path.into(), Some(guard.clone()))
}

fn load(secret: &Secret) -> Result<Option<String>> {
    secret.load()
}

#[test]
fn moves_the_plain_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tokens.json");
    let sealed = dir.path().join("tokens.sealed");
    std::fs::write(&path, "\"token\"").unwrap();
    let guard = fake(Mood::Forgetful);

    // What cannot be read back does not replace the file.
    let kept = secret(&path, &guard);
    assert!(kept.exists::<String>());
    assert_eq!(load(&kept).unwrap().as_deref(), Some("token"));
    assert!(path.exists() && !sealed.exists());

    *guard.0.lock().unwrap() = Mood::Fine;
    assert_eq!(load(&kept).unwrap().as_deref(), Some("token"));
    assert!(!path.exists() && kept.exists::<String>());
    let bytes = std::fs::read(&sealed).unwrap();
    assert!(!bytes.windows(5).any(|part| part == b"token"));
    assert_eq!(load(&secret(&path, &guard)).unwrap().unwrap(), "token");

    // An older version of the app signed in since.
    std::fs::write(&path, "\"newer\"").unwrap();
    assert_eq!(load(&kept).unwrap().unwrap(), "newer");
    assert!(!path.exists());
    kept.remove().unwrap();
    kept.remove().unwrap();
    assert!(!sealed.exists() && !kept.exists::<String>());
    assert_eq!(load(&kept).unwrap(), None);
}

#[test]
fn stays_plain_without_a_storage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub/tokens.json");
    let guard = fake(Mood::Locked);
    for kept in [Secret::with(path.clone(), None), secret(&path, &guard)] {
        kept.save(&"token").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"\"token\"");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(load(&kept).unwrap().unwrap(), "token");
        assert!(path.exists());
    }
}

#[test]
fn a_locked_storage_signs_nobody_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tokens.json");
    let sealed = dir.path().join("tokens.sealed");
    let guard = fake(Mood::Fine);
    let kept = secret(&path, &guard);
    kept.save(&"token").unwrap();
    let before = std::fs::read(&sealed).unwrap();

    *guard.0.lock().unwrap() = Mood::Locked;
    assert!(load(&kept).is_err());
    assert!(load(&Secret::with(path.clone(), None)).is_err());
    assert!(kept.exists::<String>() && !path.exists());
    assert_eq!(std::fs::read(&sealed).unwrap(), before);

    // Signing in again works meanwhile, and the new one counts.
    kept.save(&"other").unwrap();
    assert_eq!(load(&kept).unwrap().unwrap(), "other");
    *guard.0.lock().unwrap() = Mood::Fine;
    assert_eq!(load(&kept).unwrap().unwrap(), "other");
    assert!(!path.exists());
    assert_eq!(load(&kept).unwrap().unwrap(), "other");
}

#[test]
fn damaged_files_are_no_sign_in_but_stay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tokens.json");
    let sealed = dir.path().join("tokens.sealed");
    let guard = fake(Mood::Fine);
    for bytes in [&b""[..], b"garbage", &[MARK, b"garbage"].concat()] {
        std::fs::write(&sealed, bytes).unwrap();
        let kept = secret(&path, &guard);
        assert_eq!(load(&kept).unwrap(), None);
        assert!(!kept.exists::<String>());
        assert_eq!(std::fs::read(&sealed).unwrap(), bytes);
        kept.save(&"new").unwrap();
        assert!(kept.exists::<String>());
        assert_eq!(load(&kept).unwrap().unwrap(), "new");
    }
    // Half a plain file does not hide the sealed one.
    std::fs::write(&path, "\"ne").unwrap();
    assert_eq!(load(&secret(&path, &guard)).unwrap().unwrap(), "new");
}

const FOLDER: &str = "SPOTIPLAYER_TEST_VAULT";
const TIMES: u32 = 40;

/// Runs in the processes that the next test starts.
#[test]
#[ignore = "started by two_processes_take_turns"]
fn counts_in_another_process() {
    let Some(folder) = std::env::var_os(FOLDER) else {
        return;
    };
    let kept = secret(&Path::new(&folder).join("tokens.json"), &fake(Mood::Fine));
    for _ in 0..TIMES {
        let held = kept.hold();
        let count: u32 = held.load(PATIENCE).unwrap().unwrap();
        held.save(&(count + 1)).unwrap();
    }
}

#[test]
fn two_processes_take_turns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tokens.json");
    // Both also find the old file at first.
    std::fs::write(&path, "0").unwrap();
    let start = || {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact"])
            .arg("vault::tests::counts_in_another_process")
            .env(FOLDER, dir.path())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    for mut child in [start(), start()] {
        assert!(child.wait().unwrap().success());
    }
    let count: Option<u32> = secret(&path, &fake(Mood::Fine)).load().unwrap();
    assert_eq!(count, Some(2 * TIMES));
    assert!(!path.exists());
}
