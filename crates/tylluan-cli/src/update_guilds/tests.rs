use super::*;
use std::io::Write;

/// Names are written straight into the header so hostile paths can be built.
fn archive(entries: &[(&str, tar::EntryType, &str)]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, kind, body) in entries {
        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(*kind);
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, body.as_bytes()).unwrap();
    }
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&builder.into_inner().unwrap()).unwrap();
    gz.finish().unwrap()
}

const FILE: tar::EntryType = tar::EntryType::Regular;

fn installed(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    std::fs::create_dir_all(bin.join("guilds").join("core")).unwrap();
    std::fs::write(bin.join("guilds/requirements-hashes.txt"), "a==1\n").unwrap();
    std::fs::write(bin.join("guilds/core/mine.py"), "operator's own guild").unwrap();
    bin
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn update_refreshes_the_pins_keeps_operator_files_and_the_previous_tree() {
    let dir = tempfile::tempdir().unwrap();
    let bin = installed(dir.path());
    let release = archive(&[
        ("./tylluan-cli", FILE, "binary"),
        ("./guilds/", tar::EntryType::Directory, ""),
        ("./guilds/requirements-hashes.txt", FILE, "a==2\n"),
        ("./guilds/core/new.py", FILE, "new guild"),
    ]);
    let Refresh::Updated { previous: Some(previous) } = refresh(&release, &bin, "0.17.4").unwrap()
    else {
        panic!("expected a refresh with a previous copy");
    };
    assert_eq!(read(bin.join("guilds/requirements-hashes.txt")), "a==2\n");
    assert_eq!(read(bin.join("guilds/core/new.py")), "new guild");
    assert_eq!(read(bin.join("guilds/core/mine.py")), "operator's own guild");
    assert_eq!(previous, bin.join("guilds.previous-0.17.4"));
    assert_eq!(read(previous.join("requirements-hashes.txt")), "a==1\n");
    assert!(!bin.join("tylluan-cli").exists(), "only guilds are written");

    // A second update never overwrites the earlier copy.
    let Refresh::Updated { previous: Some(second) } = refresh(&release, &bin, "0.17.4").unwrap()
    else {
        panic!("expected a second refresh");
    };
    assert_ne!(second, previous);
    assert_eq!(read(previous.join("requirements-hashes.txt")), "a==1\n");
}

#[test]
fn after_the_refresh_the_next_start_applies_the_new_pins() {
    let dir = tempfile::tempdir().unwrap();
    let bin = installed(dir.path());
    let python = dir.path().join(if cfg!(windows) { ".venv/Scripts/python.exe" } else { ".venv/bin/python" });
    std::fs::create_dir_all(python.parent().unwrap()).unwrap();
    std::fs::write(&python, "").unwrap();
    let install = crate::requisitos::Install::from_exe_dir(&bin).unwrap();
    let mut runs = 0;
    let mut run = |_: &Path, _: &[std::ffi::OsString]| {
        runs += 1;
        Ok(())
    };
    use crate::requisitos::{SyncOutcome, sync};
    assert_eq!(sync(&install, &mut run), SyncOutcome::Updated);
    assert_eq!(sync(&install, &mut run), SyncOutcome::UpToDate);
    let release = archive(&[("guilds/requirements-hashes.txt", FILE, "a==2\n")]);
    refresh(&release, &bin, "0.17.4").unwrap();
    assert_eq!(sync(&install, &mut run), SyncOutcome::Updated);
    assert_eq!(runs, 4, "pip and the import check, twice");
}

#[test]
fn hostile_entries_leave_the_installation_untouched() {
    for (name, kind) in [
        ("guilds/../evil.py", FILE),
        ("guilds/core/..", FILE),
        ("guilds/core/two words.py", FILE),
        ("guilds/core/trailing.", FILE),
        ("guilds/c:evil", FILE),
        ("guilds/a\\..\\..\\evil", FILE),
        ("guilds/link.py", tar::EntryType::Symlink),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let bin = installed(dir.path());
        let release = archive(&[
            ("guilds/requirements-hashes.txt", FILE, "a==2\n"),
            (name, kind, ""),
        ]);
        assert!(refresh(&release, &bin, "0.17.4").is_err(), "{name} was accepted");
        assert_eq!(read(bin.join("guilds/requirements-hashes.txt")), "a==1\n", "{name}");
        assert!(!bin.join("evil.py").exists() && !dir.path().join("evil").exists());
        let left: Vec<_> = std::fs::read_dir(&bin).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("guilds")], "{name}: leftovers");
    }
}

#[test]
fn an_archive_without_guilds_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let bin = installed(dir.path());
    let release = archive(&[("tylluan-cli", FILE, "binary")]);
    assert!(matches!(refresh(&release, &bin, "0.17.4").unwrap(), Refresh::NotShipped));
    assert_eq!(read(bin.join("guilds/requirements-hashes.txt")), "a==1\n");
    assert!(!bin.join("guilds.previous-0.17.4").exists());
}

/// The update command has to call it, after checking the archive's hash.
#[test]
fn update_command_refreshes_guilds_after_verifying_the_archive() {
    let main = include_str!("../main.rs");
    let block = &main[main.find("Commands::Update {").unwrap()..];
    let block = &block[..block.find("Commands::Service {").unwrap()];
    let verified = block.find("verify_sha256(&bytes, &expected_hash)?").expect("hash check");
    let refreshed = block.find("update_guilds::refresh(&bytes, parent, current_ver)").expect("refresh");
    assert!(verified < refreshed);
}
