//! Parses and runs skill management commands.

use crate::{
    source,
    store::{self, Entry, InstallMode, Source, Store},
};
use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use console::{Alignment, measure_text_width, pad_str, style};
use inquire::{MultiSelect, ui::StyleSheet};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io::{IsTerminal, stderr, stdin, stdout};
use std::path::Path;
use tempfile::TempDir;

/// Top-level skill management options.
#[derive(Parser)]
#[command(
    version,
    about = "Manage skills in ~/.agents/skills",
    arg_required_else_help = true,
    after_long_help = "The store lock coordinates sklz commands only. It cannot protect edits made through open file handles during update or remove."
)]
struct Cli {
    /// Operation requested by the caller.
    #[command(subcommand)]
    command: Command,
}

/// Supported skill operations.
#[derive(Subcommand)]
enum Command {
    /// Installs skills from Git or a raw SKILL.md URL.
    #[command(about = "Install or adopt skills from Git or a raw SKILL.md URL")]
    Add(AddArgs),
    /// Lists installed skills and whether sklz manages them.
    #[command(
        about = "List installed skills and their management status",
        visible_alias = "ls"
    )]
    List,
    /// Removes managed skills.
    #[command(
        about = "Remove managed skills",
        long_about = "Remove managed skills.\n\n\
                      Leave locally edited skills and unmanaged directories untouched. \
                      If the directory is already missing, remove only the registry entry. \
                      When removing multiple skills, an error leaves earlier removals in place.",
        visible_alias = "rm"
    )]
    Remove {
        /// Exact name of the managed skill. Omit to select skills in a terminal.
        name: Option<String>,
    },
    /// Updates managed skills.
    #[command(
        about = "Update managed skills",
        long_about = "Update managed skills. With no arguments, check all of them.",
        visible_alias = "up"
    )]
    Update {
        /// Name of the managed skill.
        name: Option<String>,
        /// Selects which managed skills to update in a terminal.
        #[arg(long, conflicts_with = "name")]
        select: bool,
    },
}

/// Source and selection options for adding skills.
#[derive(Args)]
struct AddArgs {
    /// GitHub owner/repo, Git URL, local Git path, or SKILL.md URL with --exact.
    ///
    /// With no selector, installs a single skill directly or prompts in a terminal
    /// when multiple skills are found. Use --skill or --all in scripts.
    source: String,
    /// Selects every skill in the repository.
    #[arg(long, conflicts_with_all = ["skills", "exact"])]
    all: bool,
    /// Selects a skill by its exact frontmatter name; repeat for more names.
    #[arg(long = "skill", value_name = "NAME", conflicts_with = "exact")]
    skills: Vec<String>,
    /// Installs a skill by its GitHub file URL or downloads a standalone raw SKILL.md.
    #[arg(long)]
    exact: bool,
    /// Registers existing unmanaged skills that match the source without replacing files.
    #[arg(long)]
    adopt: bool,
}

/// Dispatches the requested operation against the global skills directory.
pub(crate) fn run() -> Result<()> {
    let Cli { command } = Cli::parse();
    let home = std::env::home_dir().context("could not find your home directory")?;
    match command {
        Command::Add(args) => add(&home, args),
        Command::List => list(&home),
        Command::Remove { name } => remove(&home, name),
        Command::Update { name, select } => update(&home, name, select),
    }
}

/// Prints installed skill names, management status, and local paths.
fn list(home: &Path) -> Result<()> {
    let skills = store::installed_skills(home)?;
    if skills.is_empty() {
        eprintln!("No installed skills");
        return Ok(());
    }

    let root = home.join(".agents/skills");
    let rows: Vec<_> = skills
        .into_iter()
        .map(|(name, managed)| {
            let path = root.join(&name);
            (
                name.to_string_lossy().escape_debug().to_string(),
                managed,
                path,
            )
        })
        .collect();
    let width = stdout().is_terminal().then(|| {
        rows.iter()
            .map(|(name, ..)| measure_text_width(name))
            .max()
            .unwrap_or_default()
    });
    for (name, managed, path) in rows {
        let label = if managed { "(managed)" } else { "(unmanaged)" };
        let status = style(label).magenta();
        let status = if managed { status } else { status.dim() };
        let path = path.to_string_lossy();
        let path = style(path.escape_debug()).cyan();
        if let Some(width) = width {
            let name = pad_str(&name, width, Alignment::Left, None);
            let gap = "(unmanaged)".len() - label.len() + 2;
            println!("{name}  {status}{:gap$}{path}", "");
        } else {
            println!("{name}\t{status}\t{path}");
        }
    }
    Ok(())
}

/// Adds or adopts the requested skills from Git or a raw URL.
fn add(home: &Path, args: AddArgs) -> Result<()> {
    let mode = if args.adopt {
        InstallMode::Adopt
    } else {
        InstallMode::Add
    };
    if args.exact {
        if let Some((url, path, checkout)) = source::exact_git_skill(&args.source)? {
            let dir = source::skill_dir(checkout.path(), &path)?;
            let name = source::git_skill_name(&dir)?;
            return add_skill(
                &mut Store::open(home)?,
                &name,
                Source::Git { url, path },
                mode,
                |stage| source::copy_skill(&dir, stage, &name),
            );
        }
        let bytes = source::download(&args.source)?;
        let name = source::skill_name(&bytes).context("expected raw SKILL.md, not a web page")?;
        return add_skill(
            &mut Store::open(home)?,
            &name,
            Source::Exact { url: args.source },
            mode,
            |stage| {
                fs::write(stage.join(source::SKILL_FILE), bytes)?;
                Ok(())
            },
        );
    }
    add_repo(home, &args.source, args.all, args.skills, mode)
}

/// Resolves the selected repository skills before installing or adopting them.
fn add_repo(
    home: &Path,
    input: &str,
    all: bool,
    mut requested: Vec<String>,
    mode: InstallMode,
) -> Result<()> {
    for name in &requested {
        source::validate_name(name)?;
    }
    let repo = source::git_source(input)?;
    let checkout = source::clone_repo(&repo, &[])?;
    let found = source::discover(checkout.path(), &requested)?;
    ensure!(!found.is_empty(), "no valid SKILL.md files found");
    if !all && requested.is_empty() && found.len() > 1 {
        requested = pick_repo_skills(
            home,
            found.iter().map(|(name, _)| name.clone()).collect(),
            mode,
        )?;
        if requested.is_empty() {
            return Ok(());
        }
    }

    // Resolving selections and collisions before writing any skill
    let mut selected = BTreeMap::new();
    for (name, path) in found {
        if all || requested.is_empty() || requested.contains(&name) {
            ensure!(
                !selected.contains_key(&name),
                "multiple SKILL.md files named {name}"
            );
            selected.insert(name, path);
        }
    }
    for name in requested {
        ensure!(
            selected.contains_key(&name),
            "skill {name:?} not found in {repo}"
        );
    }
    let mut store = Store::open(home)?;
    for name in selected.keys() {
        store.ensure_target(name, mode)?;
    }

    for (name, path) in selected {
        let dir = source::skill_dir(checkout.path(), &path)?;
        add_skill(
            &mut store,
            &name,
            Source::Git {
                url: repo.clone(),
                path,
            },
            mode,
            |stage| source::copy_skill(&dir, stage, &name),
        )?;
    }
    Ok(())
}

/// Prompts for repository skills or reports how to select them non-interactively.
fn pick_repo_skills(home: &Path, mut names: Vec<String>, mode: InstallMode) -> Result<Vec<String>> {
    names.sort_unstable();
    names.dedup();
    ensure!(
        stdin().is_terminal() && stderr().is_terminal(),
        "multiple skills found: {}; repeat --skill NAME or use --all",
        names.join(", ")
    );

    // Reading installed skills without holding the registry lock during the prompt
    let (installed, available) = split_skill_choices(home, names, mode)?;
    if !installed.is_empty() {
        eprintln!("Already installed:");
        for name in installed {
            eprintln!("  [*] {name}");
        }
    }
    if mode == InstallMode::Adopt && available.is_empty() {
        eprintln!("No eligible installed skills to adopt");
    }
    pick_skills("Select skills", available)
}

/// Prompts for managed skill names before opening the store for changes.
fn pick_managed_skills(home: &Path, message: &str) -> Result<Vec<String>> {
    ensure!(
        stdin().is_terminal() && stderr().is_terminal(),
        "skill selection requires a terminal; pass a skill name instead"
    );
    let names = store::managed_skill_names(home)?;
    if names.is_empty() {
        eprintln!("No managed skills");
    }
    pick_skills(message, names)
}

/// Prompts with a list of skills and the shared key hints.
fn pick_skills(message: &str, names: Vec<String>) -> Result<Vec<String>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }

    // Coloring only key names when the terminal supports color
    let (key, reset) = if std::env::var_os("NO_COLOR").is_none()
        && std::env::var_os("CLICOLOR").is_none_or(|value| value != "0")
        && std::env::var_os("TERM").is_some_and(|term| term != "dumb")
    {
        ("\x1b[36m", "\x1b[39m")
    } else {
        ("", "")
    };
    let help = format!(
        "{key}↑/↓{reset} move • {key}space{reset} toggle • {key}enter{reset} confirm • {key}esc{reset} cancel"
    );
    let prompt = MultiSelect::new(message, names);
    let render = prompt.render_config.with_help_message(StyleSheet::empty());
    Ok(prompt
        .without_filtering()
        .with_render_config(render)
        .with_help_message(&help)
        .prompt_skippable()
        .context("could not select skills")?
        .unwrap_or_default())
}

/// Separates already installed skills from selectable options.
fn split_skill_choices(
    home: &Path,
    names: Vec<String>,
    mode: InstallMode,
) -> Result<(Vec<String>, Vec<String>)> {
    let known: HashMap<_, _> = store::installed_skills(home)?.into_iter().collect();
    let skills = home.join(".agents/skills");
    let (mut installed, mut available) = (Vec::new(), Vec::new());
    for name in names {
        match known.get(OsStr::new(&name)) {
            Some(false)
                if mode == InstallMode::Adopt
                    && skills
                        .join(&name)
                        .symlink_metadata()
                        .is_ok_and(|meta| meta.is_dir()) =>
            {
                available.push(name);
            }
            Some(_) => installed.push(name),
            None if mode == InstallMode::Add => available.push(name),
            None => {}
        }
    }
    Ok((installed, available))
}

/// Applies an add operation and reports how the skill became managed.
fn add_skill(
    store: &mut Store,
    name: &str,
    source: Source,
    mode: InstallMode,
    stage_files: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    store.install(name, source, mode, stage_files)?;
    let action = if mode == InstallMode::Adopt {
        "Adopted"
    } else {
        "Installed"
    };
    println!("{action} {name}");
    Ok(())
}

/// Removes explicitly named or interactively selected managed skills.
fn remove(home: &Path, name: Option<String>) -> Result<()> {
    let names = match name {
        Some(name) => vec![name],
        None => pick_managed_skills(home, "Select skills to remove")?,
    };
    if names.is_empty() {
        return Ok(());
    }
    let mut store = Store::open(home)?;
    for name in names {
        store.remove(&name)?;
        println!("Removed {name}");
    }
    Ok(())
}

/// Updates selected registry entries, sharing one checkout per repository.
fn update(home: &Path, name: Option<String>, select: bool) -> Result<()> {
    let selected = if select {
        let names = pick_managed_skills(home, "Select skills to update")?;
        if names.is_empty() {
            return Ok(());
        }
        Some(names)
    } else {
        name.map(|name| vec![name])
    };

    // Taking a snapshot without holding the lock during fetches
    let skills = {
        let mut store = Store::open(home)?;
        if let Some(names) = selected {
            for name in &names {
                store.ensure_target(name, InstallMode::Update)?;
            }
            store.registry.skills.retain(|key, _| names.contains(key));
        }
        store.registry.skills
    };
    if skills.is_empty() {
        eprintln!("No managed skills");
        return Ok(());
    }

    if stderr().is_terminal() {
        let count = skills.len();
        let label = if count == 1 { "skill" } else { "skills" };
        eprintln!("Checking {count} managed {label}...");
    }

    // Collecting the paths each shared checkout needs before fetching
    let mut paths_by_repo = HashMap::<&str, Vec<&Path>>::new();
    for entry in skills.values() {
        if let Source::Git { url, path } = &entry.source {
            paths_by_repo.entry(url).or_default().push(path);
        }
    }

    let mut checkouts = HashMap::<&str, Result<TempDir>>::new();
    let mut failed = 0;
    for (name, entry) in &skills {
        let result = (|| match &entry.source {
            Source::Git { url, path } => {
                let checkout = checkouts
                    .entry(url)
                    .or_insert_with(|| source::clone_repo(url, &paths_by_repo[url.as_str()]))
                    .as_ref()
                    .map_err(|error| anyhow::anyhow!("{error:#}"))?;
                let dir = source::skill_dir(checkout.path(), path)?;
                apply_update(home, name, entry, |stage| {
                    source::copy_skill(&dir, stage, name)
                })
            }
            Source::Exact { url } => {
                let bytes = source::download(url)?;
                let actual = source::skill_name(&bytes)?;
                ensure!(
                    actual == *name,
                    "upstream skill name changed from {name} to {actual}"
                );
                apply_update(home, name, entry, |stage| {
                    fs::write(stage.join(source::SKILL_FILE), bytes)?;
                    Ok(())
                })
            }
        })();
        match result {
            Ok(true) => println!("{} {name}", style("UPD").green()),
            Ok(false) => println!("{} {name}", style("NOP").yellow()),
            Err(error) => {
                eprintln!("{} {name}: {error:#}", style("ERR").red().for_stderr());
                failed += 1;
            }
        }
    }
    ensure!(failed == 0, "{failed} skill update(s) failed");
    Ok(())
}

/// Applies a fetched update only if its registry entry still matches the snapshot.
fn apply_update(
    home: &Path,
    name: &str,
    entry: &Entry,
    stage_files: impl FnOnce(&Path) -> Result<()>,
) -> Result<bool> {
    let mut store = Store::open(home)?;
    ensure!(
        store.registry.skills.get(name) == Some(entry),
        "registry entry changed while fetching; retry the update"
    );
    store.install(name, entry.source.clone(), InstallMode::Update, stage_files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_only_installed_unmanaged_directories_for_adoption() -> Result<()> {
        let home = tempfile::tempdir()?;
        let skills = home.path().join(".agents/skills");
        fs::create_dir_all(skills.join("alpha"))?;
        fs::create_dir_all(skills.join("beta"))?;
        fs::write(skills.join("alpha").join(source::SKILL_FILE), "Local skill")?;
        let names = vec!["alpha".into(), "beta".into(), "missing".into()];

        let (installed, available) =
            split_skill_choices(home.path(), names.clone(), InstallMode::Add)?;
        assert_eq!(installed, ["alpha"]);
        assert_eq!(available, ["beta", "missing"]);

        let (installed, available) = split_skill_choices(home.path(), names, InstallMode::Adopt)?;
        assert!(installed.is_empty());
        assert_eq!(available, ["alpha"]);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(skills.join("alpha"), skills.join("linked"))?;
            let (installed, available) =
                split_skill_choices(home.path(), vec!["linked".into()], InstallMode::Adopt)?;
            assert_eq!(installed, ["linked"]);
            assert!(available.is_empty());
        }
        assert!(!home.path().join(".agents/sklz.lock").exists());
        Ok(())
    }
}
