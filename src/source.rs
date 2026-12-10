//! Fetches skill sources and validates their contents.

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;
use ureq::http::Uri;
use walkdir::WalkDir;

/// Standard skill manifest filename.
pub const SKILL_FILE: &str = "SKILL.md";

/// Required metadata from a skill manifest.
#[derive(Deserialize)]
struct Frontmatter {
    /// Skill name used for selection and installation.
    name: String,
    /// Human-readable summary of the skill.
    description: String,
}

/// Rejects names that violate the skill spec or cannot be used as directory names.
pub fn validate_name(name: &str) -> Result<()> {
    let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    ensure!(
        name.len() <= 64
            && name.bytes().next().is_some_and(alphanumeric)
            && name.bytes().last().is_some_and(alphanumeric)
            && name.bytes().all(|b| alphanumeric(b) || b == b'-')
            && !name.contains("--"),
        "invalid skill name {name:?}; expected lowercase letters, digits, or single separating hyphens"
    );
    #[cfg(windows)]
    ensure!(
        !matches!(name, "con" | "prn" | "aux" | "nul")
            && !(name.len() == 4
                && (name.starts_with("com") || name.starts_with("lpt"))
                && name.as_bytes()[3].is_ascii_digit()),
        "reserved Windows filename {name:?}"
    );
    Ok(())
}

/// Reads the validated name from a raw skill manifest.
pub fn skill_name(bytes: &[u8]) -> Result<String> {
    let text = std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}');
    let (first, rest) = text.split_once('\n').context("missing YAML frontmatter")?;
    ensure!(first.trim_end() == "---", "missing YAML frontmatter");
    let end: usize = rest
        .split_inclusive('\n')
        .take_while(|line| line.trim_end() != "---")
        .map(str::len)
        .sum();
    ensure!(end < rest.len(), "unterminated YAML frontmatter");
    let meta: Frontmatter =
        serde_saphyr::from_str(&rest[..end]).context("invalid YAML frontmatter")?;
    validate_name(&meta.name)?;
    ensure!(
        !meta.description.trim().is_empty(),
        "empty skill description"
    );
    Ok(meta.name)
}

/// Normalizes GitHub shorthand, Git URLs, and explicit local paths.
pub fn git_source(input: &str) -> Result<String> {
    let path = Path::new(input);
    if path.is_absolute()
        || matches!(
            path.components().next(),
            Some(Component::CurDir | Component::ParentDir)
        )
    {
        return fs::canonicalize(path)?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("local Git path is not valid UTF-8"));
    }
    if input.starts_with("https://") {
        http_uri(input)?;
        return Ok(input.to_owned());
    }
    if input.starts_with("ssh://") || input.starts_with("git@") && input.contains(':') {
        return Ok(input.to_owned());
    }
    let slug_part = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    if let Some((owner, repo)) = input.split_once('/')
        && slug_part(owner)
        && slug_part(repo.trim_end_matches(".git"))
    {
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        return Ok(format!("https://github.com/{owner}/{repo}.git"));
    }
    bail!("expected GitHub owner/repo, an HTTPS or SSH Git URL, or an explicit local Git path")
}

/// Clones the repository's default branch without history or submodules.
pub fn clone_repo(repo: &str) -> Result<TempDir> {
    let repo = git_source(repo)?;
    let checkout = tempfile::tempdir()?;
    let output = Command::new("git")
        .args([
            "clone",
            "--depth=1",
            "--no-local",
            "--no-recurse-submodules",
            "--",
            &repo,
        ])
        .arg(checkout.path())
        .env("GIT_ALLOW_PROTOCOL", "https:ssh:file")
        .output()
        .context("could not run git; repository sources require git on PATH")?;
    ensure!(
        output.status.success(),
        "git clone failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(checkout)
}

/// Parses an HTTP(S) URL without user info or a fragment.
fn http_uri(url: &str) -> Result<Uri> {
    let uri: Uri = url.parse().context("invalid HTTP(S) URL")?;
    ensure!(
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri
                .authority()
                .is_some_and(|authority| !authority.as_str().contains('@'))
            && !url.contains('#'),
        "expected an HTTP(S) URL without user info or a fragment"
    );
    Ok(uri)
}

/// Fetches a raw skill manifest with a bounded request timeout.
pub fn download(url: &str) -> Result<Vec<u8>> {
    let uri = http_uri(url)?;
    let config = ureq::Agent::config_builder()
        .https_only(uri.scheme_str() == Some("https"))
        .timeout_global(Some(Duration::from_secs(30)))
        .build();
    let agent: ureq::Agent = config.into();
    let mut response = agent.get(uri).call().context("could not fetch SKILL.md")?;
    Ok(response.body_mut().read_to_vec()?)
}

/// Finds valid skills, preferring the top-level skills directory for each name.
pub fn discover(repo: &Path, requested: &[String]) -> Result<Vec<(String, PathBuf)>> {
    let primary = repo.join("skills");
    let mut skills = if primary.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        discover_in(repo, repo_files(&primary, None))?
    } else {
        Vec::new()
    };
    let primary_names: HashSet<_> = skills.iter().map(|(name, _)| name.as_str()).collect();
    if !requested.is_empty()
        && requested
            .iter()
            .all(|name| primary_names.contains(name.as_str()))
    {
        return Ok(skills);
    }

    // Keeping fallback skills only when no portable copy has that name
    let mut fallback = discover_in(repo, repo_files(repo, Some(&primary)))?;
    fallback.retain(|(name, _)| !primary_names.contains(name.as_str()));
    skills.extend(fallback);
    Ok(skills)
}

/// Reads skill manifests from a walk and records paths relative to the checkout.
fn discover_in(
    repo: &Path,
    entries: impl Iterator<Item = walkdir::Result<walkdir::DirEntry>>,
) -> Result<Vec<(String, PathBuf)>> {
    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_name() != SKILL_FILE || !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path().strip_prefix(repo)?;
        match skill_name(&fs::read(entry.path())?) {
            Ok(name) => skills.push((name, path.parent().unwrap_or(Path::new("")).to_owned())),
            Err(error) => eprintln!("Skipping {}: {error:#}", path.display()),
        }
    }
    Ok(skills)
}

/// Resolves a skill directory without following links or entering Git metadata.
pub fn skill_dir(repo: &Path, relative: &Path) -> Result<PathBuf> {
    let mut dir = repo.to_owned();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            bail!("invalid skill path {}", relative.display());
        };
        ensure!(
            !part.eq_ignore_ascii_case(".git"),
            "invalid skill path {}",
            relative.display()
        );
        dir.push(part);
        ensure!(
            fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()),
            "skill path is missing or not a regular directory: {}",
            relative.display()
        );
    }
    Ok(dir)
}

/// Copies a validated skill directory without Git metadata or symlinks.
pub fn copy_skill(dir: &Path, destination: &Path, name: &str) -> Result<()> {
    let file = dir.join(SKILL_FILE);
    ensure!(
        fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()),
        "missing regular SKILL.md for {name}; it may have moved upstream"
    );
    ensure!(
        skill_name(&fs::read(file)?)? == name,
        "upstream skill name changed from {name}"
    );

    for entry in repo_files(dir, None).skip(1) {
        let entry = entry?;
        let target = destination.join(entry.path().strip_prefix(dir)?);
        if entry.file_type().is_dir() {
            fs::create_dir(target)?;
        } else if entry.file_type().is_file() {
            fs::copy(entry.path(), target)?;
        } else {
            bail!(
                "unsupported file in {name}: {} (symlinks are not copied)",
                entry.path().strip_prefix(dir)?.display()
            );
        }
    }
    Ok(())
}

/// Walks repository files in stable order without following links.
fn repo_files(
    dir: &Path,
    exclude: Option<&Path>,
) -> impl Iterator<Item = walkdir::Result<walkdir::DirEntry>> {
    WalkDir::new(dir)
        .follow_root_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(move |e| {
            Some(e.path()) != exclude && !e.file_name().eq_ignore_ascii_case(".git")
        })
}
