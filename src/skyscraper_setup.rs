//! Installing Skyscraper from inside the app.
//!
//! Without RetroPie-Setup, `download` gets the AppImage its developers
//! publish and unpacks it into the user's folder (#95). Unpacked, because
//! running an AppImage as it is needs FUSE, which not every system has. It
//! needs no administrator rights. Of the two builds it's the one that isn't
//! marked XDG: that one keeps its cache and accounts in `~/.skyscraper`, like
//! RetroPie's and the distribution's.
//!
//! With RetroPie-Setup, `install` does what RetroPie's own menu does: `sudo ~/RetroPie-Setup/retropie_packages.sh skyscraper _auto_`
//! (`_auto_` = RetroPie's prebuilt binary if there is one for this
//! platform, otherwise build from source).
//!
//! The script refuses to run without root and installs for `$__user`
//! (defaulting to `$SUDO_USER`), so we pass the real user explicitly —
//! otherwise a `pkexec` run would install and configure Skyscraper for root.
//!
//! No GPUI dependency, like `library` and `scraper`.

use anyhow::{anyhow, Result};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::{fs, io};

use crate::download::{self, Checksum, Client, Error, OnProgress};
use crate::installs::{Folders, Installed, Kind, Record};
use crate::manage;
use crate::scraper::{self, strip_ansi};

/// Its name in the record.
pub const NAME: &str = "skyscraper";
/// One fixed version, so its checksum can be checked. A new one comes with a
/// new ROM Manager.
pub const VERSION: &str = "3.21.2";
const APPIMAGE: &str = "https://github.com/Gemba/skyscraper/releases/download/3.21.2/Skyscraper-3.21.2-x86_64.AppImage";
const SHA256: &str = "e6fbd7b940a878b0d072914eb707c2da131dfe3877358841d8fe73282765396e";
/// Size of the download, in bytes.
pub const SIZE: u64 = 27_294_200;
pub const LICENCE: &str = "GPL-3.0";

/// The copy ROM Manager downloaded, if there is one.
pub fn own_copy(folders: &Folders) -> Option<PathBuf> {
    let record = Record::load(folders);
    let own = record.all().iter().filter(|i| i.kind == Kind::Program && i.name == NAME);
    own.filter_map(|i| Some(i.path(folders)?.join("AppRun"))).find(|p| p.is_file())
}

/// Download Skyscraper and install it for this user.
pub fn download(folders: &Folders, cancel: &AtomicBool, on_progress: OnProgress) -> Result<(), Error> {
    let checksum = Checksum::Sha256(download::sha256(SHA256));
    let appimage = Client::https().fetch(APPIMAGE, &folders.downloads(), Some(checksum), cancel, on_progress)?;
    let installed = install_appimage(&appimage, folders);
    if let Err(err) = fs::remove_file(&appimage) {
        log::warn!("couldn't delete {}: {err}", appimage.display());
    }
    installed
}

/// Unpack `appimage`, check that it starts, and put it in place.
fn install_appimage(appimage: &Path, folders: &Folders) -> Result<(), Error> {
    let to = folders.program(NAME, VERSION);
    let parent = to.parent().expect("a folder per version");
    fs::create_dir_all(parent)?;
    let tmp = tempfile::Builder::new().prefix(".unpack-").tempdir_in(parent)?;
    fs::set_permissions(appimage, fs::Permissions::from_mode(0o755))?;
    // Into `squashfs-root` in the current folder.
    let output = Command::new(appimage).arg("--appimage-extract").current_dir(&tmp).stdin(Stdio::null()).output()?;
    let unpacked = tmp.path().join("squashfs-root");
    if !output.status.success() || !unpacked.join("AppRun").is_file() {
        log::warn!("couldn't unpack Skyscraper: {}", String::from_utf8_lossy(&output.stderr).trim());
        return Err(Error::Other("Skyscraper couldn't be unpacked. Check that there's enough disk space.".into()));
    }
    // It creates its settings folder even for this, so not in the real home.
    let output = Command::new(unpacked.join("AppRun"))
        .arg("--version")
        .env("HOME", tmp.path())
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        log::warn!("Skyscraper doesn't start: {}", stderr.trim());
        return Err(Error::Other(why_not(&stderr)));
    }
    let size = size_of(&unpacked)?;
    let installed = Installed::new(folders, Kind::Program, NAME, VERSION, &to, size).map_err(|e| Error::Other(format!("{e:#}")))?;
    Record::update(folders, |record| {
        if to.exists() {
            // Left from a damaged record. Goes when `tmp` does.
            fs::rename(&to, tmp.path().join("old"))?;
        }
        download::install(&unpacked, &to)?;
        record.add(installed);
        // It started just now, so an older version isn't needed any more.
        let old = |i: &&Installed| i.kind == Kind::Program && i.name == NAME && i.version != VERSION;
        for old in record.all().iter().filter(old).cloned().collect::<Vec<_>>() {
            manage::delete_files(folders, &old)?;
            record.forget(&old);
        }
        Ok(())
    })
    .map_err(|err| err.downcast::<Error>().unwrap_or_else(|err| Error::Other(format!("{err:#}"))))
}

/// Why Skyscraper doesn't start, from what it printed.
fn why_not(stderr: &str) -> String {
    let library = stderr.split_once("error while loading shared libraries: ").and_then(|(_, rest)| rest.split(':').next());
    match library {
        // Not on every desktop, and the AppImage leaves it to the system.
        Some("libOpenGL.so.0") => "Skyscraper needs the \"libopengl0\" package. Install it, then try again.".into(),
        Some(library) => format!("Skyscraper needs {library}, which isn't on this system."),
        None => "Skyscraper doesn't start on this system.".into(),
    }
}

/// Bytes in all the files of the folder `dir`. Links aren't followed.
fn size_of(dir: &Path) -> io::Result<u64> {
    fs::read_dir(dir)?.try_fold(0, |sum, entry| {
        let entry = entry?;
        let meta = entry.metadata()?;
        Ok(sum + if meta.is_dir() { size_of(&entry.path())? } else { meta.len() })
    })
}

/// How we get root for RetroPie-Setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elevation {
    /// `sudo -n` works without a password (the RetroPie default for `pi`).
    Sudo,
    /// polkit's `pkexec`: the desktop shows its own password prompt.
    Pkexec,
    /// Already root, or (debug builds only) told to skip elevation.
    None,
}

/// `~/RetroPie-Setup/retropie_packages.sh`, if this is a RetroPie install.
pub fn retropie_setup_script() -> Option<PathBuf> {
    let script = dirs::home_dir()?.join("RetroPie-Setup").join("retropie_packages.sh");
    script.is_file().then_some(script)
}

pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
        .unwrap_or(false)
}

/// Pick the least intrusive way to get root that will actually work.
pub fn elevation() -> Option<Elevation> {
    if cfg!(debug_assertions) && std::env::var_os("ROM_MANAGER_SETUP_NO_ELEVATE").is_some() {
        return Some(Elevation::None);
    }
    let passwordless_sudo = Command::new("sudo")
        .args(["-n", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if passwordless_sudo {
        Some(Elevation::Sudo)
    } else if on_path("pkexec") {
        Some(Elevation::Pkexec)
    } else {
        None
    }
}

fn current_user() -> Option<String> {
    std::env::var("USER").ok().filter(|u| !u.is_empty()).or_else(|| {
        let out = Command::new("id").arg("-un").output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|u| !u.is_empty())
    })
}

/// Program + arguments for the install run.
pub fn install_command(script: &Path, user: &str, elevation: Elevation) -> (OsString, Vec<OsString>) {
    let mut args: Vec<OsString> = vec![
        "env".into(),
        format!("__user={user}").into(),
        script.as_os_str().to_owned(),
        "skyscraper".into(),
        "_auto_".into(),
    ];
    match elevation {
        Elevation::Sudo => {
            args.insert(0, "-n".into());
            ("sudo".into(), args)
        }
        Elevation::Pkexec => ("pkexec".into(), args),
        Elevation::None => (args.remove(0), args),
    }
}

/// What to show when the app can't install it by itself.
pub fn manual_command() -> &'static str {
    "sudo ~/RetroPie-Setup/retropie_packages.sh skyscraper"
}

/// Run `program`, calling `on_line` with each non-empty output line (ANSI
/// colours stripped). On failure the error carries the last few lines.
pub fn run_streaming(program: &OsString, args: &[OsString], on_line: &dyn Fn(&str)) -> Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("couldn't start {}: {e}", program.to_string_lossy()))?;

    // stderr on its own thread so neither pipe can fill up and stall the run.
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stderr_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let mut tail: VecDeque<String> = VecDeque::with_capacity(8);
    for line in BufReader::new(child.stdout.take().expect("piped stdout")).lines() {
        let Ok(line) = line else { break };
        let line = strip_ansi(&line).trim().to_string();
        if line.is_empty() {
            continue;
        }
        on_line(&line);
        if tail.len() == 8 {
            tail.pop_front();
        }
        tail.push_back(line);
    }
    let status = child.wait()?;
    let stderr = stderr_reader.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let detail = stderr
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::to_string)
        .or_else(|| tail.back().cloned())
        .unwrap_or_else(|| "no output".into());
    Err(anyhow!("exited with {:?}: {detail}", status.code()))
}

/// Install Skyscraper via RetroPie-Setup. Blocking — call from a background
/// task. `on_line` gets the installer's output as it runs.
pub fn install(on_line: &dyn Fn(&str)) -> Result<()> {
    let script = retropie_setup_script()
        .ok_or_else(|| anyhow!("RetroPie-Setup wasn't found in your home folder"))?;
    let user = current_user().ok_or_else(|| anyhow!("couldn't tell which user to install for"))?;
    let elevation = elevation().ok_or_else(|| {
        anyhow!("no way to get administrator rights (needs passwordless sudo or pkexec) — run `{}` in a terminal", manual_command())
    })?;
    let (program, args) = install_command(&script, &user, elevation);
    run_streaming(&program, &args, on_line)
        .map_err(|e| anyhow!("RetroPie-Setup failed: {e}"))?;
    if scraper::skyscraper_binary().is_none() {
        return Err(anyhow!("RetroPie-Setup finished, but Skyscraper still isn't on this system"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Stands in for the AppImage: unpacks an `AppRun` that runs `app`.
    fn appimage(dir: &Path, app: &str) -> PathBuf {
        let file = dir.join("Skyscraper.AppImage");
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = --appimage-extract ] && mkdir squashfs-root && cd squashfs-root || exit 1\n\
             cat > AppRun <<'END'\n#!/bin/sh\n{app}\nEND\nchmod +x AppRun\n"
        );
        // Written by another process: one of ours, forked by another test,
        // could still have it open, and then it can't be run.
        let status = Command::new("sh").args(["-c", "printf %s \"$1\" > \"$2\"", "sh", &script]).arg(&file).status();
        assert!(status.unwrap().success());
        file
    }

    #[test]
    fn installs_the_appimage_unpacked() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = Folders::in_dir(tmp.path());
        assert_eq!(own_copy(&folders), None);
        let program = folders.program(NAME, VERSION);
        // The second replaces the first.
        for _ in 0..2 {
            install_appimage(&appimage(tmp.path(), "touch \"$HOME/made\""), &folders).unwrap();
            assert_eq!(own_copy(&folders), Some(program.join("AppRun")));
        }
        assert_eq!(Record::load(&folders).all().len(), 1);
        let left = fs::read_dir(program.parent().unwrap()).unwrap().count();
        assert_eq!(left, 1, "nothing but the version's folder");
        fs::remove_file(program.join("AppRun")).unwrap();
        assert_eq!(own_copy(&folders), None);
    }

    #[test]
    fn an_update_replaces_the_older_version() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = Folders::in_dir(tmp.path());
        let old = folders.program(NAME, "3.0.0");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("AppRun"), "").unwrap();
        let item = Installed::new(&folders, Kind::Program, NAME, "3.0.0", &old, 1).unwrap();
        Record::update(&folders, |r| { r.add(item); Ok(()) }).unwrap();
        assert_eq!(manage::list(&folders, None)[0].update.as_deref(), Some(VERSION));

        install_appimage(&appimage(tmp.path(), "false"), &folders).unwrap_err();
        assert_eq!(own_copy(&folders), Some(old.join("AppRun")), "the old one stays if the new one fails");
        install_appimage(&appimage(tmp.path(), "true"), &folders).unwrap();
        assert!(!old.exists());
        assert_eq!(own_copy(&folders), Some(folders.program(NAME, VERSION).join("AppRun")));
        assert_eq!(manage::list(&folders, None).iter().map(|d| d.update.clone()).collect::<Vec<_>>(), [None]);
    }

    #[test]
    fn one_that_does_not_start_is_not_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let folders = Folders::in_dir(tmp.path());
        let app = "echo error while loading shared libraries: libOpenGL.so.0: cannot open >&2; exit 127";
        let err = install_appimage(&appimage(tmp.path(), app), &folders).unwrap_err();
        assert!(err.to_string().contains("libopengl0"), "{err}");
        assert_eq!(own_copy(&folders), None);
        assert!(!folders.program(NAME, VERSION).exists());
        assert_eq!(why_not("x: error while loading shared libraries: libfoo.so.1: no"), "Skyscraper needs libfoo.so.1, which isn't on this system.");
        assert_eq!(why_not("Segmentation fault"), "Skyscraper doesn't start on this system.");
    }

    #[test]
    fn the_download_is_one_version() {
        assert_eq!(APPIMAGE.matches(VERSION).count(), 2);
        download::sha256(SHA256);
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn sudo_install_matches_retropie_and_keeps_the_user() {
        let script = Path::new("/home/pi/RetroPie-Setup/retropie_packages.sh");
        let (program, args) = install_command(script, "pi", Elevation::Sudo);
        assert_eq!(program, "sudo");
        assert_eq!(
            strings(&args),
            ["-n", "env", "__user=pi", "/home/pi/RetroPie-Setup/retropie_packages.sh", "skyscraper", "_auto_"]
        );
    }

    #[test]
    fn pkexec_install_passes_the_user_explicitly() {
        let script = Path::new("/home/pi/RetroPie-Setup/retropie_packages.sh");
        let (program, args) = install_command(script, "pi", Elevation::Pkexec);
        assert_eq!(program, "pkexec");
        assert_eq!(strings(&args)[..2], ["env", "__user=pi"]);
    }

    #[test]
    fn unelevated_runs_the_script_through_env() {
        let (program, args) = install_command(Path::new("/x.sh"), "pi", Elevation::None);
        assert_eq!(program, "env");
        assert_eq!(strings(&args), ["__user=pi", "/x.sh", "skyscraper", "_auto_"]);
    }

    #[test]
    fn streams_lines_and_reports_failures() {
        let seen = Mutex::new(Vec::new());
        let sh: OsString = "sh".into();
        let ok = run_streaming(
            &sh,
            &["-c".into(), "printf '\\033[1;32mBuilding\\033[0m\\n\\nDone\\n'".into()],
            &|l| seen.lock().unwrap().push(l.to_string()),
        );
        assert!(ok.is_ok());
        assert_eq!(*seen.lock().unwrap(), ["Building", "Done"]);

        let err = run_streaming(&sh, &["-c".into(), "echo boom >&2; exit 3".into()], &|_| {}).unwrap_err();
        assert!(err.to_string().contains("boom"), "{err}");
    }
}
