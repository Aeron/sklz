//! Tracks installed skills and protects local files during changes.

use crate::source::{SKILL_FILE, validate_name};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::{NamedTempFile, TempDir};
use walkdir::WalkDir;

/// Location used to fetch a skill again.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Source {
    /// Skill directory in a Git repository.
    Git {
        /// Normalized repository URL or absolute local path.
        #[serde(alias = "repo")]
        url: String,
        /// Skill directory relative to the checkout root.
        path: PathBuf,
    },
    /// Standalone skill manifest served over HTTP(S).
    Exact {
        /// URL of the raw skill manifest.
        url: String,
    },
}

/// Expected state of a skill before applying staged files.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    /// Absent from both the registry and the skills directory.
    Add,
    /// Present on disk and not yet registered.
    Adopt,
    /// Already registered and unchanged locally.
    Update,
}

/// Source and verified fingerprint of a managed skill.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Entry {
    /// Upstream location for future updates.
    pub source: Source,
    /// Fingerprint of the last installed or adopted contents.
    digest: String,
}

/// On-disk catalog of managed skills.
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Registry {
    /// Managed entries keyed by local skill name.
    pub skills: BTreeMap<String, Entry>,
}

impl Registry {
    /// Loads the registry if present and validates its keys.
    fn load(root: &Path) -> Result<Self> {
        let path = root.join("sklz.toml");
        let registry: Self = match fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        for name in registry.skills.keys() {
            validate_name(name)?;
        }
        Ok(registry)
    }
}

/// Reads managed names in order without locking the registry.
pub fn managed_skill_names(home: &Path) -> Result<Vec<String>> {
    Ok(Registry::load(&home.join(".agents"))?
        .skills
        .into_keys()
        .collect())
}

/// Reads installed directory names and their registry membership in name order.
pub fn installed_skills(home: &Path) -> Result<Vec<(OsString, bool)>> {
    let root = home.join(".agents");
    let registry = Registry::load(&root)?;
    let path = root.join("skills");
    let entries = match fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };

    // Matching on directory names without parsing or hashing installed manifests
    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry?;
        let manifest = entry.path().join(SKILL_FILE);
        match fs::metadata(&manifest) {
            Ok(meta) if meta.is_file() => {
                let name = entry.file_name();
                let managed = name
                    .to_str()
                    .is_some_and(|name| registry.skills.contains_key(name));
                skills.push((name, managed));
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => eprintln!(
                "Skipping {}: {error}",
                manifest.to_string_lossy().escape_debug()
            ),
        }
    }
    skills.sort_unstable();
    Ok(skills)
}

/// Locked view of the global skills directory and registry.
pub struct Store {
    /// Registry snapshot updated after each successful operation.
    pub registry: Registry,
    /// Path to the global `.agents` directory.
    root: PathBuf,
    /// Exclusive registry lock held for the lifetime of the store.
    _lock: File,
}

impl Store {
    /// Locks the global store and loads its registry if present.
    pub fn open(home: &Path) -> Result<Self> {
        let root = home.join(".agents");
        fs::create_dir_all(&root)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("sklz.lock"))?;
        lock.try_lock()
            .context("could not lock sklz state; another command may be running")?;
        let pending = root.join(PENDING_DIR);
        let registry = if path_present(&pending)? {
            recover_pending(&root, &pending).with_context(|| {
                format!(
                    "interrupted skill change; recovery files in {}",
                    pending.display()
                )
            })?
        } else {
            Registry::load(&root)?
        };
        Ok(Self {
            registry,
            root,
            _lock: lock,
        })
    }

    /// Checks that the current installation can be targeted by this operation.
    pub fn ensure_target(&self, name: &str, mode: InstallMode) -> Result<()> {
        let managed = self.registry.skills.contains_key(name);
        if mode == InstallMode::Update {
            ensure!(managed, "{name:?} is not managed by sklz");
            return Ok(());
        }
        ensure!(
            !managed,
            "{name} is already managed; use sklz update {name}"
        );
        let skills = self.root.join("skills");
        let path = skills.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if mode == InstallMode::Adopt && meta.is_dir() => {
                // Checking the spelling recorded on disk, not the filesystem lookup rules
                for entry in fs::read_dir(&skills)
                    .with_context(|| format!("reading {}", skills.display()))?
                {
                    if entry?.file_name() == name {
                        return Ok(());
                    }
                }
                bail!(
                    "installed directory does not match the exact spelling {name:?}; left untouched"
                )
            }
            Ok(_) if mode == InstallMode::Adopt => {
                bail!("not a regular directory: {}", path.display())
            }
            Ok(_) => bail!(
                "refusing to replace unmanaged {}; use --adopt if it matches upstream",
                path.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                ensure!(
                    mode == InstallMode::Add,
                    "no installed skill at {}",
                    path.display()
                );
                Ok(())
            }
            Err(error) => Err(error).with_context(|| format!("checking {}", path.display())),
        }
    }

    /// Stages upstream files and returns whether the registry changed.
    pub fn install(
        &mut self,
        name: &str,
        source: Source,
        mode: InstallMode,
        stage_files: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<bool> {
        self.ensure_target(name, mode)?;
        let skills = self.root.join("skills");
        let destination = skills.join(name);
        let stage = tempfile::Builder::new()
            .prefix(".sklz-stage-")
            .tempdir_in(&self.root)?;
        let staged = stage.path().join("skill");
        fs::create_dir(&staged)?;
        stage_files(&staged)?;
        let digest = fingerprint(&staged)?;

        // Checking for local changes after fetching, close to the replacement
        if mode == InstallMode::Add {
            self.ensure_target(name, mode)?;
        } else {
            let local = fingerprint(&destination)
                .with_context(|| format!("cannot verify installed {name}; left untouched"))?;
            if mode == InstallMode::Adopt {
                ensure!(
                    local == digest,
                    "installed {name} differs from upstream; left untouched"
                );
            } else {
                let entry = &self.registry.skills[name];
                ensure!(
                    local == entry.digest,
                    "{name} has local edits; left untouched"
                );
                if digest == entry.digest {
                    return Ok(false);
                }
            }
        }

        // Preparing the registry before touching the installed skill
        let mut next = self.registry.clone();
        next.skills
            .insert(name.to_owned(), Entry { source, digest });
        let publish_registry = self.stage_registry(&next)?;
        if mode == InstallMode::Adopt {
            self.ensure_target(name, mode)?;
            publish_registry()?;
        } else {
            fs::create_dir_all(skills)?;
            change_skill(
                &self.root,
                stage,
                PendingChange {
                    name: name.to_owned(),
                    before: self
                        .registry
                        .skills
                        .get(name)
                        .map(|entry| entry.digest.clone()),
                    after: Some(next.skills[name].digest.clone()),
                },
                publish_registry,
            )?;
        }
        self.registry = next;
        Ok(true)
    }

    /// Removes a managed skill without deleting local changes.
    pub fn remove(&mut self, name: &str) -> Result<()> {
        validate_name(name)?;
        let entry = self
            .registry
            .skills
            .get(name)
            .with_context(|| format!("{name:?} is not managed by sklz"))?;
        let destination = self.root.join("skills").join(name);

        // Checking installed files before staging a backup for removal
        let stage = match fs::symlink_metadata(&destination) {
            Ok(_) => {
                let local = fingerprint(&destination)
                    .with_context(|| format!("cannot verify installed {name}; left untouched"))?;
                ensure!(
                    local == entry.digest,
                    "{name} has local edits; left untouched"
                );
                Some(
                    tempfile::Builder::new()
                        .prefix(".sklz-stage-")
                        .tempdir_in(&self.root)?,
                )
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("checking {}", destination.display()));
            }
        };

        // Clearing the registry even when there are no files left to remove
        let mut next = self.registry.clone();
        next.skills.remove(name);
        let publish_registry = self.stage_registry(&next)?;
        if let Some(stage) = stage {
            change_skill(
                &self.root,
                stage,
                PendingChange {
                    name: name.to_owned(),
                    before: Some(entry.digest.clone()),
                    after: None,
                },
                publish_registry,
            )?;
        } else {
            publish_registry()?;
        }
        self.registry = next;
        Ok(())
    }

    /// Prepares the next registry for atomic publication.
    fn stage_registry(&self, next: &Registry) -> Result<impl FnOnce() -> Result<()>> {
        let mut manifest = NamedTempFile::new_in(&self.root)?;
        manifest.write_all(toml::to_string_pretty(next)?.as_bytes())?;
        manifest.as_file().sync_all()?;
        let path = self.root.join("sklz.toml");
        Ok(move || {
            manifest.persist(path).context("writing the registry")?;
            Ok(())
        })
    }
}

/// Location of the one active file transaction under the store lock.
const PENDING_DIR: &str = ".sklz-pending";

/// Registry fingerprints before and after a change to an installed directory.
#[derive(Deserialize, Serialize)]
struct PendingChange {
    name: String,
    before: Option<String>,
    after: Option<String>,
}

impl PendingChange {
    /// Publishes the journal and its stage together before moving installed files.
    fn begin(&self, stage: &Path, pending: &Path) -> Result<()> {
        let mut journal = File::create(stage.join("change.toml"))?;
        journal.write_all(toml::to_string(self)?.as_bytes())?;
        journal.sync_all()?;
        drop(journal);
        fs::rename(stage, pending).context("recording the pending skill change")
    }

    /// Restores the original layout without discarding any edits in the backup.
    fn rollback(&self, pending: &Path, destination: &Path) -> Result<()> {
        let backup = pending.join("previous");
        let staged = pending.join("skill");
        let before = self.before.is_some();
        let after = self.after.is_some();
        let layout = skill_layout(pending, destination)?;
        if layout == (false, after, before) {
            return Ok(());
        }
        let published = layout == (before, false, after);
        ensure!(
            published || layout == (before, after, false),
            "unexpected files for pending change to {}",
            self.name
        );

        // Checking the published replacement before moving it out of the way
        if let Some(expected) = &self.after
            && published
        {
            ensure!(
                fingerprint(destination)? == *expected,
                "replacement for {} has local edits",
                self.name
            );
            fs::rename(destination, staged)?;
        }
        if before {
            fs::rename(backup, destination)?;
        }
        Ok(())
    }
}

/// Reports whether a path is occupied, including by a dangling symlink.
fn path_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("checking {}", path.display())),
    }
}

/// Checks which of the backup, staged replacement, and installed paths exist.
fn skill_layout(pending: &Path, destination: &Path) -> Result<(bool, bool, bool)> {
    Ok((
        path_present(&pending.join("previous"))?,
        path_present(&pending.join("skill"))?,
        path_present(destination)?,
    ))
}

/// Finishes a committed change or rolls back an uncommitted one.
fn recover_pending(root: &Path, pending: &Path) -> Result<Registry> {
    ensure!(
        pending.symlink_metadata()?.is_dir(),
        "invalid transaction directory"
    );
    let change: PendingChange = toml::from_str(&fs::read_to_string(pending.join("change.toml"))?)?;
    validate_name(&change.name)?;
    ensure!(
        change.before != change.after,
        "invalid transaction fingerprints"
    );
    let registry = Registry::load(root)?;
    let current = registry.skills.get(&change.name).map(|entry| &entry.digest);
    let destination = root.join("skills").join(&change.name);
    if current == change.after.as_ref() {
        ensure!(
            skill_layout(pending, &destination)?
                == (change.before.is_some(), false, change.after.is_some()),
            "unexpected files for committed change to {}",
            change.name
        );
    } else {
        ensure!(
            current == change.before.as_ref(),
            "registry changed for {}",
            change.name
        );
        change.rollback(pending, &destination)?;
    }

    // Taking the journal out of service before deleting any recovery files
    let trash = tempfile::tempdir_in(root)?;
    fs::rename(pending, trash.path().join("finished"))?;
    Ok(registry)
}

/// Replaces or removes skill files and rolls back if the registry cannot be committed.
fn change_skill(
    root: &Path,
    stage: TempDir,
    change: PendingChange,
    publish_registry: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let pending = root.join(PENDING_DIR);
    change.begin(stage.path(), &pending)?;
    let destination = root.join("skills").join(&change.name);
    let result = (|| -> Result<()> {
        if let Some(expected) = &change.before {
            let backup = pending.join("previous");
            fs::rename(&destination, &backup).context("backing up the installed skill")?;

            // Catching saves before the move; the store lock cannot coordinate open file handles
            let actual = fingerprint(&backup)
                .with_context(|| format!("cannot verify backup of {}", change.name))?;
            ensure!(
                actual == *expected,
                "{} has local edits; left untouched",
                change.name
            );
        }
        if change.after.is_some() {
            ensure!(
                !path_present(&destination)?,
                "{} appeared during installation",
                destination.display()
            );
            fs::rename(pending.join("skill"), &destination)
                .context("publishing the staged skill")?;
        }
        publish_registry()
    })();
    if let Err(error) = &result
        && let Err(restore_error) = change.rollback(&pending, &destination)
    {
        bail!(
            "{error:#}; rollback failed: {restore_error:#}; recovery files in {}",
            pending.display()
        );
    }
    fs::rename(&pending, stage.path()).with_context(|| {
        format!(
            "could not clear transaction; recovery files in {}",
            pending.display()
        )
    })?;
    result
}

/// Hashes paths, file kinds, contents, and Unix executable bits in stable order.
fn fingerprint(dir: &Path) -> Result<String> {
    ensure!(
        fs::symlink_metadata(dir)?.is_dir(),
        "not a regular directory: {}",
        dir.display()
    );
    let mut digest = blake3::Hasher::new();
    for item in WalkDir::new(dir).min_depth(1).sort_by_file_name() {
        let item = item?;
        let path = item
            .path()
            .strip_prefix(dir)?
            .as_os_str()
            .as_encoded_bytes();
        digest.update(&(path.len() as u64).to_le_bytes());
        digest.update(path);
        if item.file_type().is_dir() {
            digest.update(b"d");
        } else if item.file_type().is_file() {
            digest.update(b"f");
            let file = File::open(item.path())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                digest.update(&[(file.metadata()?.permissions().mode() & 0o111) as u8]);
            }
            let content = blake3::Hasher::new().update_reader(file)?.finalize();
            digest.update(content.as_bytes());
        } else {
            bail!("unsupported file: {}", item.path().display());
        }
    }
    Ok(digest.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_fixture() -> Result<(TempDir, Store, TempDir, PendingChange, Registry)> {
        let home = tempfile::tempdir()?;
        let mut store = Store::open(home.path())?;
        let source = Source::Exact {
            url: "https://example.test/SKILL.md".to_owned(),
        };
        store.install("alpha", source, InstallMode::Add, |stage| {
            fs::write(stage.join(SKILL_FILE), b"original")?;
            Ok(())
        })?;
        let stage = tempfile::tempdir_in(&store.root)?;
        let staged = stage.path().join("skill");
        fs::create_dir(&staged)?;
        fs::write(staged.join(SKILL_FILE), b"replacement")?;
        let mut next = store.registry.clone();
        let digest = fingerprint(&staged)?;
        next.skills.get_mut("alpha").unwrap().digest = digest.clone();
        let change = PendingChange {
            name: "alpha".to_owned(),
            before: Some(store.registry.skills["alpha"].digest.clone()),
            after: Some(digest),
        };
        Ok((home, store, stage, change, next))
    }

    #[test]
    fn recovers_interrupted_changes_at_rename_boundaries() -> Result<()> {
        for cut in ["journal", "backup", "replacement", "registry", "edited"] {
            let (home, store, stage, change, next) = update_fixture()?;
            let pending = store.root.join(PENDING_DIR);
            let destination = store.root.join("skills/alpha");
            let installed = destination.join(SKILL_FILE);
            change.begin(stage.path(), &pending)?;
            if cut != "journal" {
                fs::rename(&destination, pending.join("previous"))?;
            }
            if matches!(cut, "replacement" | "registry" | "edited") {
                fs::rename(pending.join("skill"), &destination)?;
            }
            if cut == "registry" {
                store.stage_registry(&next)?()?;
            }
            if cut == "edited" {
                fs::write(&installed, b"local edit")?;
            }
            drop(store);

            if cut == "edited" {
                let error = Store::open(home.path()).err().unwrap();
                assert!(error.to_string().contains(&pending.display().to_string()));
                assert_eq!(fs::read(installed)?, b"local edit");
                assert_eq!(
                    fs::read(pending.join("previous").join(SKILL_FILE))?,
                    b"original"
                );
                continue;
            }
            let store = Store::open(home.path())?;
            let (contents, digest) = if cut == "registry" {
                (b"replacement".as_slice(), change.after.unwrap())
            } else {
                (b"original".as_slice(), change.before.unwrap())
            };
            assert_eq!(fs::read(installed)?, contents, "{cut}");
            assert_eq!(store.registry.skills["alpha"].digest, digest, "{cut}");
            assert!(!pending.exists(), "{cut}");
        }
        Ok(())
    }

    #[test]
    fn preserves_edits_saved_after_staging_the_registry() -> Result<()> {
        for remove in [false, true] {
            let (_home, store, stage, mut change, mut next) = update_fixture()?;
            if remove {
                change.after = None;
                next.skills.remove("alpha");
                fs::remove_dir_all(stage.path().join("skill"))?;
            }
            let publish = store.stage_registry(&next)?;
            let installed = store.root.join("skills/alpha").join(SKILL_FILE);
            fs::write(&installed, b"local save")?;
            let error = change_skill(&store.root, stage, change, publish).unwrap_err();
            assert!(error.to_string().contains("has local edits"));
            assert_eq!(fs::read(installed)?, b"local save");
            assert_eq!(
                Registry::load(&store.root)?.skills["alpha"].digest,
                store.registry.skills["alpha"].digest
            );
            assert!(!store.root.join(PENDING_DIR).exists());
        }
        Ok(())
    }

    #[test]
    fn restores_previous_skill_if_registry_publish_fails() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut store = Store::open(home.path())?;
        let source = Source::Exact {
            url: "https://example.test/SKILL.md".to_owned(),
        };
        store.install("alpha", source.clone(), InstallMode::Add, |stage| {
            fs::write(stage.join("SKILL.md"), b"original")?;
            Ok(())
        })?;

        let manifest = store.root.join("sklz.toml");
        fs::remove_file(&manifest)?;
        fs::create_dir(&manifest)?;
        let error = store
            .install("alpha", source, InstallMode::Update, |stage| {
                fs::write(stage.join("SKILL.md"), b"replacement")?;
                Ok(())
            })
            .unwrap_err();
        assert!(error.to_string().contains("writing the registry"));
        let installed = store.root.join("skills/alpha/SKILL.md");
        assert_eq!(fs::read(&installed)?, b"original");

        let error = store.remove("alpha").unwrap_err();
        assert!(error.to_string().contains("writing the registry"));
        assert_eq!(fs::read(&installed)?, b"original");
        assert!(store.registry.skills.contains_key("alpha"));
        Ok(())
    }
}
