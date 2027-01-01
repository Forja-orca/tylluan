//! The staging base: on a shared `/tmp` the working copies must be readable by
//! this user only (review finding 3). Windows temp directories already are.
//!
//! Standard library only, so it can also be tested alone with `rustc --test`.

use std::io;
use std::path::Path;

/// Creates `base/name` and leaves both readable by the current user only.
pub fn create(base: &Path, name: &str) -> io::Result<std::path::PathBuf> {
    let dir = base.join(name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        let mut private = std::fs::DirBuilder::new();
        private.mode(0o700);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(base)?;
        // Not following a link: somebody else may have planted the base.
        let found = std::fs::symlink_metadata(base)?;
        if !found.is_dir() {
            return Err(io::Error::other("the staging base is not a directory"));
        }
        private.create(&dir)?;
        // What this process just created is owned by the current user.
        let me = std::fs::metadata(&dir)?.uid();
        if let Some(why) = refusal(found.is_dir(), found.uid(), me) {
            let _ = std::fs::remove_dir(&dir);
            return Err(io::Error::other(why));
        }
        std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o700))?;
    }
    std::fs::create_dir_all(dir.join("work"))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)] // only the unix bodies use them
    use super::*;

    #[cfg_attr(not(unix), allow(dead_code))]
    struct Tmp(std::path::PathBuf);

    #[cfg_attr(not(unix), allow(dead_code))]
    impl Tmp {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("sbx-test-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn base_and_copy_are_private_even_if_the_base_was_open() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let mode = |path: &Path| std::fs::metadata(path).unwrap().mode() & 0o777;
            let tmp = Tmp::new("mode");
            let base = tmp.0.join("base");
            std::fs::create_dir(&base).unwrap();
            std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o777)).unwrap();
            let dir = create(&base, "one").unwrap();
            assert_eq!(mode(&base), 0o700);
            assert_eq!(mode(&dir), 0o700);
            let fresh = tmp.0.join("fresh");
            create(&fresh, "one").unwrap();
            assert_eq!(mode(&fresh), 0o700);
        }
    }

    #[test]
    fn a_base_that_is_a_link_is_refused() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let tmp = Tmp::new("link");
            let elsewhere = tmp.0.join("elsewhere");
            std::fs::create_dir(&elsewhere).unwrap();
            symlink(&elsewhere, tmp.0.join("base")).unwrap();
            assert!(create(&tmp.0.join("base"), "one").is_err());
            assert!(!elsewhere.join("one").exists());
        }
    }

    /// Needs root to give the directory away; says so when it cannot.
    #[test]
    fn a_base_owned_by_somebody_else_is_refused() {
        #[cfg(unix)]
        {
            let tmp = Tmp::new("owner");
            let base = tmp.0.join("base");
            std::fs::create_dir(&base).unwrap();
            if std::os::unix::fs::chown(&base, Some(65534), None).is_err() {
                eprintln!("SKIPPED: not root, cannot create a foreign directory");
                return;
            }
            assert!(create(&base, "one").is_err());
            assert!(!base.join("one").exists());
        }
    }
}

/// Why an existing staging base cannot be trusted, if it cannot.
#[cfg(any(unix, test))]
fn refusal(is_dir: bool, owner: u32, me: u32) -> Option<&'static str> {
    if !is_dir {
        Some("the staging base is not a directory")
    } else if owner != me {
        Some("the staging base belongs to another user")
    } else {
        None
    }
}

#[cfg(test)]
mod decision_tests {
    use super::refusal;

    #[test]
    fn only_a_real_directory_of_this_user_is_a_base() {
        assert_eq!(refusal(true, 1000, 1000), None);
        assert!(
            refusal(true, 1001, 1000).is_some(),
            "somebody else's directory"
        );
        assert!(refusal(false, 1000, 1000).is_some(), "a link or a file");
    }
}
