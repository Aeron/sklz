//! Exercises the command line in isolated homes with local Git and HTTP sources.

use anyhow::{Result, ensure};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::thread;
use tempfile::tempdir;

/// Runs Git without inheriting the user's Git configuration.
fn git(repo: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", repo.join("no-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn commit(repo: &Path) -> Result<()> {
    git(repo, &["add", "--all"])?;
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "commit",
            "--no-gpg-sign",
            "-m",
            "fixture",
        ],
    )
}

fn markdown(name: &str, body: &str) -> String {
    format!("---\nname: '{name}'\ndescription: >-\n  An example skill.\n---\n{body}\n")
}

fn write_skill(repo: &Path, name: &str, body: &str) -> Result<()> {
    let dir = repo.join("skills/group").join(name);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("SKILL.md"), markdown(name, body))?;
    Ok(())
}

fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sklz"));
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("CLICOLOR_FORCE");
    command
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn failure(output: Output) -> String {
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn help_uses_command_descriptions_and_shows_update_alias() -> Result<()> {
    let home = tempdir()?;
    let help = success(
        cli(home.path())
            .env("NO_COLOR", "1")
            .arg("--help")
            .output()?,
    );
    for (command, description) in [
        ("add", "Install or adopt skills"),
        ("list", "List installed skills"),
        ("remove", "Remove managed skills"),
        ("update", "Update managed skills"),
    ] {
        assert!(help.lines().any(|line| {
            line.trim_start().strip_prefix(command).is_some_and(|rest| {
                rest.starts_with(' ') && rest.trim_start().starts_with(description)
            })
        }));
        let output = cli(home.path())
            .env("NO_COLOR", "1")
            .args([command, "--help"])
            .output()?;
        assert!(success(output).starts_with(description));
    }
    assert!(help.contains("[alias: up]"));
    Ok(())
}

#[test]
fn lists_no_skills_without_creating_state_in_a_fresh_home() -> Result<()> {
    let home = tempdir()?;
    let output = cli(home.path()).arg("list").output()?;
    assert_eq!(output.stderr, b"No installed skills\n");
    assert!(success(output).is_empty());
    assert!(!home.path().join(".agents").exists());
    Ok(())
}

#[test]
fn lists_installed_skills_by_name_and_registry_membership() -> Result<()> {
    let repo = tempdir()?;
    let home = tempdir()?;
    let skills = home.path().join(".agents/skills");
    let local = skills.join("alpha");
    fs::create_dir_all(&local)?;
    fs::write(local.join("SKILL.md"), markdown("local-name", "Unmanaged"))?;
    let alpha = format!(
        "alpha\t(unmanaged)\t{}\n",
        local.to_string_lossy().escape_debug()
    );
    assert_eq!(success(cli(home.path()).arg("list").output()?), alpha);
    assert!(!home.path().join(".agents/sklz.lock").exists());

    git(repo.path(), &["init", "-b", "trunk"])?;
    write_skill(repo.path(), "beta", "Managed")?;
    write_skill(repo.path(), "missing", "Removed locally")?;
    commit(repo.path())?;
    success(
        cli(home.path())
            .args(["add", repo.path().to_str().unwrap(), "--all"])
            .output()?,
    );
    fs::remove_dir_all(skills.join("missing"))?;
    fs::write(skills.join("beta/SKILL.md"), "Locally edited")?;
    fs::write(skills.join("README.md"), "Not a skill")?;
    fs::create_dir(skills.join("notes"))?;
    let beta = skills.join("beta");
    let expected = format!(
        "{alpha}beta\t(managed)\t{}\n",
        beta.to_string_lossy().escape_debug()
    );
    #[cfg(unix)]
    let expected = {
        use std::os::unix::fs::symlink;
        symlink(&local, skills.join("linked"))?;
        symlink(skills.join("missing"), skills.join("broken"))?;
        symlink("looped", skills.join("looped"))?;
        let linked = skills.join("linked");
        let odd = skills.join("odd\tname\n");
        fs::create_dir(&odd)?;
        fs::write(odd.join("SKILL.md"), "Unmanaged")?;
        format!(
            "{expected}linked\t(unmanaged)\t{}\nodd\\tname\\n\t(unmanaged)\t{}\n",
            linked.to_string_lossy().escape_debug(),
            odd.to_string_lossy().escape_debug()
        )
    };
    for command in ["list", "ls"] {
        let output = cli(home.path()).arg(command).output()?;
        #[cfg(unix)]
        {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("Skipping") && stderr.contains("looped/SKILL.md"));
        }
        assert_eq!(success(output), expected);
    }
    Ok(())
}

#[test]
fn remove_deletes_a_managed_directory_and_clears_stale_entries() -> Result<()> {
    let repo = tempdir()?;
    let home = tempdir()?;
    let skills = home.path().join(".agents/skills");
    git(repo.path(), &["init", "-b", "trunk"])?;
    write_skill(repo.path(), "alpha", "Managed")?;
    write_skill(repo.path(), "beta", "Also managed")?;
    fs::write(repo.path().join("skills/group/alpha/asset.bin"), [42])?;
    commit(repo.path())?;
    success(
        cli(home.path())
            .args(["add", repo.path().to_str().unwrap(), "--all"])
            .output()?,
    );

    let registry = home.path().join(".agents/sklz.toml");
    let before = fs::read(&registry)?;
    for command in ["remove", "rm"] {
        let stderr = failure(cli(home.path()).arg(command).output()?);
        assert!(stderr.contains("skill selection requires a terminal; pass a skill name instead"));
    }
    assert_eq!(fs::read(registry)?, before);
    assert!(skills.join("alpha/SKILL.md").is_file());
    assert!(skills.join("beta/SKILL.md").is_file());

    assert_eq!(
        success(cli(home.path()).args(["remove", "alpha"]).output()?),
        "Removed alpha\n"
    );
    assert!(!skills.join("alpha").exists());
    assert_eq!(
        success(cli(home.path()).arg("list").output()?),
        format!(
            "beta\t(managed)\t{}\n",
            skills.join("beta").to_string_lossy().escape_debug()
        )
    );

    fs::remove_dir_all(skills.join("beta"))?;
    assert_eq!(
        success(cli(home.path()).args(["rm", "beta"]).output()?),
        "Removed beta\n"
    );
    let output = cli(home.path()).arg("update").output()?;
    assert_eq!(output.stderr, b"No managed skills\n");
    assert!(success(output).is_empty());
    Ok(())
}

#[test]
fn remove_leaves_edited_and_unmanaged_skills_untouched() -> Result<()> {
    let repo = tempdir()?;
    let home = tempdir()?;
    let skills = home.path().join(".agents/skills");
    let registry = home.path().join(".agents/sklz.toml");
    git(repo.path(), &["init", "-b", "trunk"])?;
    write_skill(repo.path(), "alpha", "Managed")?;
    commit(repo.path())?;
    success(
        cli(home.path())
            .args(["add", repo.path().to_str().unwrap()])
            .output()?,
    );
    let before = fs::read(&registry)?;
    let local = skills.join("local");
    fs::create_dir(&local)?;
    fs::write(local.join("SKILL.md"), "Unmanaged")?;
    fs::write(skills.join("alpha/notes.txt"), "Local notes")?;

    for (name, error) in [
        ("alpha", "has local edits"),
        ("local", "is not managed by sklz"),
        ("../skills", "invalid skill name"),
    ] {
        assert!(failure(cli(home.path()).args(["rm", name]).output()?).contains(error));
    }
    assert_eq!(
        fs::read_to_string(skills.join("alpha/notes.txt"))?,
        "Local notes"
    );
    assert_eq!(fs::read_to_string(local.join("SKILL.md"))?, "Unmanaged");

    #[cfg(unix)]
    {
        let installed = skills.join("alpha");
        let original = home.path().join("original");
        fs::rename(&installed, &original)?;
        fs::remove_file(original.join("notes.txt"))?;
        std::os::unix::fs::symlink(&original, &installed)?;
        assert!(
            failure(cli(home.path()).args(["rm", "alpha"]).output()?)
                .contains("not a regular directory")
        );
        assert_eq!(fs::read_link(&installed)?, original);
        assert!(original.join("SKILL.md").is_file());
    }
    assert_eq!(fs::read(registry)?, before);
    Ok(())
}

#[test]
fn preserves_a_case_renamed_skill() -> Result<()> {
    let repo = tempdir()?;
    let home = tempdir()?;
    let skills = home.path().join(".agents/skills");
    let registry = home.path().join(".agents/sklz.toml");
    git(repo.path(), &["init", "-b", "trunk"])?;
    write_skill(repo.path(), "alpha", "Original")?;
    commit(repo.path())?;
    success(cli(home.path()).arg("add").arg(repo.path()).output()?);
    let before = fs::read(&registry)?;

    // Renaming via an intermediate name for case-insensitive filesystems
    let installed = skills.join("alpha");
    let renamed = skills.join("Alpha");
    let temporary = skills.join("temp-alpha");
    fs::rename(&installed, &temporary)?;
    fs::rename(&temporary, &renamed)?;
    assert_eq!(
        success(cli(home.path()).arg("list").output()?),
        format!(
            "Alpha\t(unmanaged)\t{}\n",
            renamed.to_string_lossy().escape_debug()
        )
    );
    let expected = if installed.try_exists()? {
        let message = "does not match the exact spelling";
        assert!(failure(cli(home.path()).args(["remove", "alpha"]).output()?).contains(message));
        message
    } else {
        "no installed skill"
    };

    write_skill(repo.path(), "alpha", "Remote update")?;
    commit(repo.path())?;
    assert!(failure(cli(home.path()).arg("update").output()?).contains(expected));
    assert_eq!(fs::read(&registry)?, before);
    assert_eq!(
        fs::read_to_string(renamed.join("SKILL.md"))?,
        markdown("alpha", "Original")
    );
    Ok(())
}

#[test]
fn selects_skills_and_updates_changed_directories() -> Result<()> {
    let repo = tempdir()?;
    let home = tempdir()?;
    let all_home = tempdir()?;
    let source = repo.path().to_str().unwrap();
    let skills = home.path().join(".agents/skills");
    let all_skills = all_home.path().join(".agents/skills");
    git(repo.path(), &["init", "-b", "trunk"])?;
    for name in ["alpha", "beta", "gamma"] {
        write_skill(repo.path(), name, "Original")?;
    }
    let alpha = repo.path().join("skills/group/alpha");
    fs::write(alpha.join("asset.bin"), [0, 42, 255])?;
    commit(repo.path())?;

    let stderr = failure(cli(home.path()).args(["add", source]).output()?);
    assert!(stderr.contains("multiple skills found: alpha, beta, gamma"));
    assert!(stderr.contains("repeat --skill NAME or use --all"));
    assert!(!home.path().join(".agents").exists());
    assert!(
        failure(
            cli(home.path())
                .args(["add", source, "--skill", "alpha", "--skill", "unknown"])
                .output()?
        )
        .contains("not found")
    );
    for args in [
        ["--skills", "alpha", "beta"],
        ["--skill", "alpha", "beta"],
        ["--all", "--skill", "alpha"],
    ] {
        failure(cli(home.path()).args(["add", source]).args(args).output()?);
    }
    assert!(!skills.exists());
    success(
        cli(home.path())
            .args(["add", source, "--skill", "alpha", "--skill", "beta"])
            .output()?,
    );
    assert_eq!(fs::read(skills.join("alpha/asset.bin"))?, [0, 42, 255]);
    assert!(skills.join("beta/SKILL.md").is_file());
    assert!(!skills.join("gamma").exists());
    success(
        cli(all_home.path())
            .args(["add", source, "--all"])
            .output()?,
    );
    assert!(all_skills.join("gamma/SKILL.md").is_file());

    // Changing unrelated repository files does not change the installed digest
    let registry = home.path().join(".agents/sklz.toml");
    let original_registry = fs::read(&registry)?;
    fs::write(repo.path().join("README.md"), "Unrelated")?;
    commit(repo.path())?;
    let output = cli(home.path()).arg("update").output()?;
    assert!(output.stderr.is_empty());
    assert_eq!(success(output), "NOP alpha\nNOP beta\n");
    assert_eq!(fs::read(&registry)?, original_registry);

    fs::remove_file(alpha.join("asset.bin"))?;
    fs::write(alpha.join("replacement.txt"), "New asset")?;
    write_skill(repo.path(), "beta", "Remote beta")?;
    commit(repo.path())?;

    let stderr = failure(cli(home.path()).args(["update", "--select"]).output()?);
    assert!(stderr.contains("skill selection requires a terminal; pass a skill name instead"));
    let stderr = failure(
        cli(home.path())
            .args(["update", "alpha", "--select"])
            .output()?,
    );
    assert!(stderr.contains("cannot be used with"));
    assert_eq!(fs::read(&registry)?, original_registry);
    assert!(skills.join("alpha/asset.bin").is_file());

    assert_eq!(
        success(cli(home.path()).args(["up", "alpha"]).output()?),
        "UPD alpha\n"
    );
    assert!(!skills.join("alpha/asset.bin").exists());
    assert_eq!(
        fs::read_to_string(skills.join("alpha/replacement.txt"))?,
        "New asset"
    );
    assert_eq!(
        fs::read_to_string(skills.join("beta/SKILL.md"))?,
        markdown("beta", "Original")
    );

    fs::write(all_skills.join("alpha/notes.txt"), "Local notes")?;
    fs::remove_dir_all(repo.path().join("skills/group/gamma"))?;
    commit(repo.path())?;
    let output = cli(all_home.path()).arg("update").output()?;
    assert_eq!(output.stdout, b"UPD beta\n");
    let stderr = failure(output);
    assert!(stderr.starts_with("ERR alpha: alpha has local edits"));
    assert!(stderr.lines().any(|line| line.starts_with("ERR gamma: ")));
    assert!(stderr.contains("2 skill update(s) failed"));
    assert_eq!(
        fs::read_to_string(all_skills.join("alpha/notes.txt"))?,
        "Local notes"
    );
    assert!(all_skills.join("alpha/asset.bin").is_file());
    assert_eq!(
        fs::read_to_string(all_skills.join("beta/SKILL.md"))?,
        markdown("beta", "Remote beta")
    );
    assert!(all_skills.join("gamma/SKILL.md").is_file());
    Ok(())
}

#[test]
fn looks_outside_top_level_skills_only_for_missing_names() -> Result<()> {
    let repo = tempdir()?;
    let preferred_home = tempdir()?;
    let mixed_home = tempdir()?;
    git(repo.path(), &["init", "-b", "trunk"])?;
    write_skill(repo.path(), "alpha", "Portable skill")?;
    let plugin = repo.path().join("plugins/example");
    write_skill(&plugin, "alpha", "Plugin variant")?;
    write_skill(&plugin, "beta", "Plugin only")?;
    write_skill(&plugin, "Invalid", "Malformed skill name")?;
    commit(repo.path())?;

    let add =
        |home: &Path, args: &[&str]| cli(home).arg("add").arg(repo.path()).args(args).output();
    let output = add(preferred_home.path(), &["--skill", "alpha"])?;
    assert!(output.stderr.is_empty(), "{:?}", output);
    assert_eq!(success(output), "Installed alpha\n");
    assert_eq!(
        success(add(
            mixed_home.path(),
            &["--skill", "alpha", "--skill", "beta"]
        )?),
        "Installed alpha\nInstalled beta\n"
    );
    for home in [&preferred_home, &mixed_home] {
        assert_eq!(
            fs::read_to_string(home.path().join(".agents/skills/alpha/SKILL.md"))?,
            markdown("alpha", "Portable skill")
        );
    }
    Ok(())
}

#[test]
fn keeps_agent_only_skills_and_rejects_duplicates_within_skills() -> Result<()> {
    let repo = tempdir()?;
    let home = tempdir()?;
    git(repo.path(), &["init", "-b", "trunk"])?;
    write_skill(&repo.path().join(".agents"), "agent-only", "Agent only")?;
    write_skill(repo.path(), "alpha", "Portable skill")?;
    let duplicate = repo.path().join("skills/SKILL.md");
    fs::write(&duplicate, markdown("alpha", "Duplicate"))?;
    commit(repo.path())?;

    let add_all = || {
        cli(home.path())
            .arg("add")
            .arg(repo.path())
            .arg("--all")
            .output()
    };
    assert!(failure(add_all()?).contains("multiple SKILL.md files named alpha"));
    fs::remove_file(duplicate)?;
    commit(repo.path())?;
    assert_eq!(
        success(add_all()?),
        "Installed agent-only\nInstalled alpha\n"
    );
    Ok(())
}

#[test]
fn preserves_unmanaged_destinations_and_rejects_source_symlinks() -> Result<()> {
    let repo = tempdir()?;
    let home = tempdir()?;
    let source = repo.path().to_str().unwrap();
    let installed = home.path().join(".agents/skills/alpha");
    git(repo.path(), &["init", "-b", "trunk"])?;
    fs::write(repo.path().join("SKILL.md"), markdown("alpha", "Original"))?;
    commit(repo.path())?;
    fs::create_dir_all(&installed)?;
    fs::write(installed.join("notes.txt"), "Keep me")?;
    assert!(failure(cli(home.path()).args(["add", source]).output()?).contains("unmanaged"));
    assert_eq!(fs::read_to_string(installed.join("notes.txt"))?, "Keep me");
    fs::remove_dir_all(&installed)?;

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(repo.path(), &installed)?;
        assert!(
            failure(cli(home.path()).args(["add", source, "--adopt"]).output()?)
                .contains("not a regular directory")
        );
        assert_eq!(fs::read_link(&installed)?, repo.path());
        fs::remove_file(&installed)?;

        std::os::unix::fs::symlink("/outside", repo.path().join("link"))?;
        commit(repo.path())?;
        assert!(
            failure(cli(home.path()).args(["add", source]).output()?)
                .contains("symlinks are not copied")
        );
        assert!(!installed.exists());
        git(repo.path(), &["rm", "link"])?;
        commit(repo.path())?;
    }

    success(cli(home.path()).args(["add", source]).output()?);
    assert!(installed.join("SKILL.md").is_file());
    assert!(!installed.join(".git").exists());
    assert_eq!(
        success(cli(home.path()).arg("update").output()?),
        "NOP alpha\n"
    );
    Ok(())
}

#[test]
fn adopts_a_matching_git_skill_without_replacing_it() -> Result<()> {
    let repo = tempdir()?;
    let home = tempdir()?;
    let source = repo.path().to_str().unwrap();
    let installed = home.path().join(".agents/skills/alpha");
    let registry = home.path().join(".agents/sklz.toml");
    let manifest = markdown("alpha", "Original");
    git(repo.path(), &["init", "-b", "trunk"])?;
    write_skill(repo.path(), "alpha", "Original")?;
    write_skill(repo.path(), "alpha-extra", "Other skill")?;
    let mirror = repo.path().join(".openclaw/skills/alpha");
    fs::create_dir_all(&mirror)?;
    fs::write(mirror.join("SKILL.md"), markdown("alpha", "Agent variant"))?;
    fs::write(repo.path().join("skills/group/alpha/asset.bin"), [42])?;
    commit(repo.path())?;

    let adopt = || {
        cli(home.path())
            .args(["add", source, "--adopt", "--skill", "alpha"])
            .output()
    };
    assert!(failure(adopt()?).contains("no installed skill"));
    let mixed_case = installed.with_file_name("Alpha");
    fs::create_dir_all(&mixed_case)?;
    fs::write(mixed_case.join("SKILL.md"), &manifest)?;
    fs::write(mixed_case.join("asset.bin"), [42])?;
    let expected = if installed.exists() {
        "does not match the exact spelling"
    } else {
        "no installed skill"
    };
    assert!(failure(adopt()?).contains(expected));
    assert!(!registry.exists());
    let temporary = installed.with_file_name("temp-alpha");
    fs::rename(mixed_case, &temporary)?;
    fs::rename(temporary, &installed)?;
    let skill_file = installed.join("SKILL.md");
    let asset = installed.join("asset.bin");
    fs::write(&skill_file, &manifest)?;
    fs::write(&asset, [99])?;
    assert!(failure(adopt()?).contains("differs from upstream"));
    assert_eq!(fs::read(&asset)?, [99]);
    assert!(!registry.exists());

    fs::write(&asset, [42])?;
    #[cfg(unix)]
    let before = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&skill_file)?.ino()
    };
    assert!(success(adopt()?).contains("Adopted alpha"));
    assert!(!installed.with_file_name("alpha-extra").exists());
    assert_eq!(fs::read_to_string(&skill_file)?, manifest);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::metadata(&skill_file)?.ino(), before);
    }
    assert!(failure(adopt()?).contains("already managed"));
    assert_eq!(
        success(cli(home.path()).arg("update").output()?),
        "NOP alpha\n"
    );

    write_skill(repo.path(), "alpha", "Remote update")?;
    commit(repo.path())?;
    assert_eq!(
        success(cli(home.path()).arg("update").output()?),
        "UPD alpha\n"
    );
    assert_eq!(
        fs::read_to_string(&skill_file)?,
        markdown("alpha", "Remote update")
    );
    Ok(())
}

#[test]
fn tracks_the_directory_selected_by_an_exact_github_url() -> Result<()> {
    let repo = tempdir()?;
    let home = tempdir()?;
    let repo_url = "https://github.com/cursor/plugins.git";
    let url = "https://github.com/cursor/plugins/raw/refs/heads/release/current/pstack/skills/unslop/SKILL.md";
    let path = "pstack/skills/unslop";
    let dir = repo.path().join(path);
    let trace = home.path().join("packets.log");
    git(repo.path(), &["init", "-b", "release/current"])?;
    git(repo.path(), &["config", "uploadpack.allowFilter", "true"])?;
    write_skill(repo.path(), "unslop", "Portable duplicate")?;
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("SKILL.md"), markdown("unslop", "Selected plugin"))?;
    fs::write(dir.join("asset.bin"), [42])?;
    write_skill(repo.path(), "alpha", "Also selected")?;
    commit(repo.path())?;
    let unrelated = success(
        Command::new("git")
            .current_dir(repo.path())
            .args(["rev-parse", "HEAD:skills/group/unslop/SKILL.md"])
            .output()?,
    );

    let run = |args: &[&str]| {
        cli(home.path())
            .env("GIT_TRACE_PACKET", &trace)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", repo.path().join("no-config"))
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", repo.path().display()),
            )
            .env("GIT_CONFIG_VALUE_0", repo_url)
            .args(args)
            .output()
    };
    assert_eq!(
        success(run(&["add", "--exact", url])?),
        "Installed unslop\n"
    );
    let installed = home.path().join(".agents/skills/unslop");
    assert_eq!(
        fs::read_to_string(installed.join("SKILL.md"))?,
        markdown("unslop", "Selected plugin")
    );
    assert_eq!(fs::read(installed.join("asset.bin"))?, [42]);
    let registry = home.path().join(".agents/sklz.toml");
    let text = fs::read_to_string(&registry)?;
    let parsed = toml::from_str::<toml::Value>(&text)?;
    let source = parsed["skills"]["unslop"]["source"].as_table().unwrap();
    assert_eq!(source.len(), 3);
    assert_eq!(source["kind"].as_str(), Some("git"));
    assert_eq!(source["url"].as_str(), Some(repo_url));
    assert_eq!(source["path"].as_str(), Some(path));
    assert_eq!(
        success(run(&["add", repo_url, "--skill", "alpha"])?),
        "Installed alpha\n"
    );
    fs::remove_file(&trace)?;
    assert_eq!(success(run(&["update"])?), "NOP alpha\nNOP unslop\n");
    let packets = fs::read_to_string(&trace)?;
    assert!(packets.contains("filter blob:none"));
    assert!(!packets.contains(&format!("want {}", unrelated.trim())));

    // Reading a legacy Git entry before writing the updated source
    let text = fs::read_to_string(&registry)?;
    fs::write(&registry, text.replace("\nurl = ", "\nrepo = "))?;
    fs::write(dir.join("asset.bin"), [99])?;
    commit(repo.path())?;
    assert_eq!(success(run(&["update"])?), "NOP alpha\nUPD unslop\n");
    assert_eq!(fs::read(installed.join("asset.bin"))?, [99]);

    fs::remove_dir_all(repo.path().join("skills/group/alpha"))?;
    fs::write(dir.join("asset.bin"), [100])?;
    commit(repo.path())?;
    let output = run(&["update"])?;
    assert_eq!(output.stdout, b"UPD unslop\n");
    assert!(failure(output).starts_with("ERR alpha: skill path is missing"));
    assert!(home.path().join(".agents/skills/alpha/SKILL.md").is_file());
    assert_eq!(fs::read(installed.join("asset.bin"))?, [100]);
    Ok(())
}

#[test]
fn downloads_and_updates_only_the_exact_file_without_git() -> Result<()> {
    let home = tempdir()?;
    let adopt_home = tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/raw?format=markdown", listener.local_addr()?);
    let body = markdown("alpha", "Updated");
    let responses = [
        markdown("alpha", "Original"),
        markdown("alpha", "Unwanted replacement"),
        markdown("alpha", "Original"),
        markdown("alpha", "Original"),
        body.clone(),
        body.clone(),
        "<html>Not markdown</html>".to_owned(),
        markdown("other", "Renamed"),
        markdown("alpha", "Stale after removal"),
    ];
    let server_home = home.path().to_owned();
    let last = responses.len() - 1;
    let server = thread::spawn(move || -> Result<()> {
        for (index, body) in responses.into_iter().enumerate() {
            let (mut socket, _) = listener.accept()?;
            let mut request = BufReader::new(&mut socket);
            let mut line = String::new();
            request.read_line(&mut line)?;
            assert!(line.starts_with("GET /raw?format=markdown "), "{line:?}");
            loop {
                line.clear();
                if request.read_line(&mut line)? == 0 || line == "\r\n" {
                    break;
                }
            }
            if index == 0 {
                assert!(!server_home.join(".agents/sklz.lock").exists());
            }
            if index == last {
                assert_eq!(
                    success(cli(&server_home).args(["remove", "alpha"]).output()?),
                    "Removed alpha\n"
                );
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )?;
        }
        Ok(())
    });
    let run_at = |home: &Path, args: &[&str]| {
        cli(home)
            .env("PATH", "")
            .env("NO_PROXY", "127.0.0.1")
            .args(args)
            .output()
    };
    let run = |args: &[&str]| run_at(home.path(), args);
    success(run(&["add", "--exact", &url])?);
    let installed = home.path().join(".agents/skills/alpha");
    assert_eq!(fs::read_dir(&installed)?.count(), 1);
    assert!(failure(run(&["add", "--exact", &url])?).contains("already managed"));
    assert_eq!(
        fs::read_to_string(installed.join("SKILL.md"))?,
        markdown("alpha", "Original")
    );
    let adopted = adopt_home.path().join(".agents/skills/alpha");
    fs::create_dir_all(&adopted)?;
    fs::copy(installed.join("SKILL.md"), adopted.join("SKILL.md"))?;
    let notes = adopted.join("notes.txt");
    fs::write(&notes, "Keep me")?;
    let adopt = || run_at(adopt_home.path(), &["add", "--exact", &url, "--adopt"]);
    assert!(failure(adopt()?).contains("differs from upstream"));
    assert_eq!(fs::read_to_string(&notes)?, "Keep me");
    fs::remove_file(notes)?;
    assert!(success(adopt()?).contains("Adopted alpha"));

    success(run(&["update", "alpha"])?);
    assert_eq!(fs::read_to_string(installed.join("SKILL.md"))?, body);
    success(run_at(adopt_home.path(), &["update", "alpha"])?);
    assert_eq!(fs::read_to_string(adopted.join("SKILL.md"))?, body);
    assert!(failure(run(&["update"])?).contains("missing YAML frontmatter"));
    assert!(failure(run(&["update"])?).contains("upstream skill name changed"));
    assert_eq!(fs::read_to_string(installed.join("SKILL.md"))?, body);
    assert!(failure(run(&["update"])?).contains("registry entry changed while fetching"));
    assert!(!installed.exists());
    server.join().unwrap()?;
    Ok(())
}
