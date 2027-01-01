//! Fetches skill sources and validates their contents.

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};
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
    if let Some((owner, repo)) = input.split_once('/')
        && let Some(url) = github_repo(owner, repo)
    {
        return Ok(url);
    }
    bail!("expected GitHub owner/repo, an HTTPS or SSH Git URL, or an explicit local Git path")
}

/// Builds a GitHub clone URL from valid repository slug parts.
fn github_repo(owner: &str, repo: &str) -> Option<String> {
    let slug_part = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    (slug_part(owner) && slug_part(repo.trim_end_matches(".git"))).then(|| {
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        format!("https://github.com/{owner}/{repo}.git")
    })
}

/// Clones the default branch, limiting remote checkouts to known directories when possible.
pub fn clone_repo(repo: &str, paths: &[&Path]) -> Result<TempDir> {
    let repo = git_source(repo)?;
    let checkout = tempfile::tempdir()?;

    // Keeping full checkouts for discovery, root skills, and paths Git may misread
    let sparse = !Path::new(&repo).is_absolute()
        && !paths.is_empty()
        && paths.iter().all(|path| sparse_path(path));
    let mut clone = Command::new("git");
    clone.args([
        "clone",
        "--depth=1",
        "--no-local",
        "--no-recurse-submodules",
    ]);
    if sparse {
        clone.args(["--filter=blob:none", "--no-checkout"]);
    }
    run_git(clone.args(["--", &repo]).arg(checkout.path()), "clone")?;

    if sparse {
        let git = || {
            let mut command = Command::new("git");
            command
                .current_dir(checkout.path())
                .args(["--git-dir=.git", "--work-tree=."]);
            command
        };
        run_git(
            git()
                .args(["sparse-checkout", "set", "--cone", "--"])
                .args(paths),
            "sparse-checkout",
        )?;
        run_git(
            git().args(["read-tree", "-mu", "--no-recurse-submodules", "HEAD"]),
            "read-tree",
        )?;
    }
    Ok(checkout)
}

/// Reports whether Git can interpret the directory as a literal cone path.
fn sparse_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|component| {
            matches!(component, Component::Normal(part) if part.to_str().is_some_and(|part| {
                part.trim() == part
                    && !part.eq_ignore_ascii_case(".git")
                    && !part.contains(['*', '?', '[', ']', '\\', '\0', '\n', '\r'])
            }))
        })
}

/// Runs a bounded Git command against the temporary checkout.
fn run_git(command: &mut Command, operation: &str) -> Result<()> {
    // Capturing stderr without a pipe that a Git helper could hold open
    let mut errors = tempfile::tempfile()?;
    let mut child = command
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env("GIT_ALLOW_PROTOCOL", "https:ssh:file")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors.try_clone()?)
        .spawn()
        .context("could not run git; repository sources require git on PATH")?;
    if !wait_for_git(&mut child, operation, Duration::from_secs(120))?.success() {
        errors.rewind()?;
        let mut stderr = Vec::new();
        errors.read_to_end(&mut stderr)?;
        bail!(
            "git {operation} failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        );
    }
    Ok(())
}

/// Waits for Git until the deadline, then kills and reaps the process.
fn wait_for_git(child: &mut Child, operation: &str, timeout: Duration) -> Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if let Err(error) = child.kill()
                && child.try_wait()?.is_none()
            {
                return Err(error).with_context(|| format!("stopping timed-out git {operation}"));
            }
            child.wait()?;
            bail!("git {operation} timed out after {timeout:?}");
        }
        thread::sleep(remaining.min(Duration::from_millis(25)));
    }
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

/// Finds and checks out a skill link that follows the repository's default branch.
pub fn exact_git_skill(url: &str) -> Result<Option<(String, PathBuf, TempDir)>> {
    let uri = http_uri(url)?;
    let Some((repo, target)) = github_skill_url(&uri) else {
        return Ok(None);
    };
    let checkout = clone_repo(&repo, &[])?;
    let head = Command::new("git")
        .current_dir(checkout.path())
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .output()?;
    if !head.status.success() {
        return Ok(None);
    }

    // Matching the entire branch name before interpreting the remaining slashes as a path
    let file = std::str::from_utf8(&head.stdout)?
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("refs/heads/")
        .and_then(|branch| target.strip_prefix(branch))
        .and_then(|rest| rest.strip_prefix('/'));
    let Some(file) = file else { return Ok(None) };
    let path = Path::new(file).parent().unwrap_or(Path::new("")).to_owned();
    Ok(Some((repo, path, checkout)))
}

/// Parses a GitHub file link without guessing where a slash-delimited ref ends.
fn github_skill_url(uri: &Uri) -> Option<(String, &str)> {
    let authority = uri.authority()?.as_str();
    if uri.scheme_str() != Some("https") || uri.query().is_some() {
        return None;
    }
    let (owner, rest) = uri.path().strip_prefix('/')?.split_once('/')?;
    let (repo, target) = rest.split_once('/')?;
    let (mut target, raw) = if authority.eq_ignore_ascii_case("github.com") {
        let (route, rest) = target.split_once('/')?;
        match route {
            "raw" => (rest, true),
            "blob" => (rest, false),
            _ => return None,
        }
    } else if authority.eq_ignore_ascii_case("raw.githubusercontent.com") {
        (target, true)
    } else {
        return None;
    };
    if let Some(branch_target) = target.strip_prefix("refs/heads/") {
        target = branch_target;
    } else if target.starts_with("refs/")
        || raw
            && target.split_once('/').is_some_and(|(reference, _)| {
                reference.len() == 40 && reference.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
    {
        return None;
    }
    if target.rsplit_once('/')?.1 != SKILL_FILE
        || target.contains(['%', '\\', ':'])
        || target
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return None;
    }
    Some((github_repo(owner, repo)?, target))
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

/// Reads the frontmatter name of a Git skill without following a manifest symlink.
pub fn git_skill_name(dir: &Path) -> Result<String> {
    let file = dir.join(SKILL_FILE);
    ensure!(
        fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()),
        "missing regular SKILL.md at {}; it may have moved upstream",
        dir.display()
    );
    skill_name(&fs::read(file)?)
}

/// Copies a validated skill directory without Git metadata or symlinks.
pub fn copy_skill(dir: &Path, destination: &Path, name: &str) -> Result<()> {
    ensure!(
        git_skill_name(dir)? == name,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn stops_a_stalled_git_child() -> Result<()> {
        let mut child = Command::new("sleep").arg("10").spawn()?;
        let error = wait_for_git(&mut child, "clone", Duration::from_millis(20)).unwrap_err();
        assert!(error.to_string().contains("git clone timed out"));
        assert!(child.try_wait()?.is_some());
        Ok(())
    }

    #[test]
    fn recognizes_github_skill_links() {
        for url in [
            "https://github.com/cursor/plugins/raw/refs/heads/main/pstack/skills/unslop/SKILL.md",
            "https://github.com/cursor/plugins/blob/main/pstack/skills/unslop/SKILL.md",
            "https://raw.githubusercontent.com/cursor/plugins/main/pstack/skills/unslop/SKILL.md",
        ] {
            let uri = http_uri(url).unwrap();
            assert_eq!(
                github_skill_url(&uri),
                Some((
                    "https://github.com/cursor/plugins.git".to_owned(),
                    "main/pstack/skills/unslop/SKILL.md"
                ))
            );
        }
    }

    #[test]
    fn leaves_other_urls_as_raw_downloads() {
        for url in [
            "https://github.com.example/cursor/plugins/raw/main/SKILL.md",
            "https://github.com/cursor/plugins/raw/refs/tags/v1/SKILL.md",
            "https://github.com/cursor/plugins/raw/0123456789abcdef0123456789abcdef01234567/SKILL.md",
            "https://raw.githubusercontent.com/cursor/plugins/0123456789abcdef0123456789abcdef01234567/SKILL.md",
            "https://github.com/cursor/plugins/raw/main/../SKILL.md",
            "https://github.com/cursor/plugins/raw/main/%2e%2e/SKILL.md",
            "https://github.com/cursor/plugins/raw/main/SKILL.md?token=example",
            "https://github.com/cursor/plugins/raw/main/other.md",
        ] {
            let uri = http_uri(url).unwrap();
            assert!(github_skill_url(&uri).is_none(), "{url}");
        }
    }
}
