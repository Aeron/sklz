# Sklz

A standalone CLI for managing agent skills in
`~/.agents/skills`. No runtime or package manager required.

## Motivation

Yes, `npx skills` exists and the idea is fine, but I think that such a simple
and direct tool must not depend on a runtime or package manager (let alone Node
and NPM).

So, that’s it: a single binary to manage agent skills. It uses the Git already on
your machine for repositories, downloads raw manifests directly, and keeps its
registry in TOML.

## Features

- **Git sources**: install one, several, or all skills, including their assets,
  from a local or remote Git repository. Sklz prefers the top-level `skills/`
  copy when the same name also appears elsewhere in the repository.
- **Direct links**: track the whole skill directory from a default-branch
  GitHub link to `SKILL.md`, or just the manifest from a standalone raw URL.
- **Terminal picker**: choose which skills to add, adopt, update, or remove.
- **Skill listing**: see installed skills and which ones Sklz manages.
- **Adoption**: register an installed skill that matches its source without
  rewriting its files.
- **Local edit protection**: refuse to update or remove managed skills with
  local edits.
- **Recovery**: use the registry to finish cleanup or roll back interrupted
  changes to installed skills.

## Usage

Download an archive from the
[releases page](https://github.com/Aeron/sklz/releases) or install with
Homebrew:

```sh
brew install aeron/tap/sklz
```

For Cargo, run `cargo install sklz --locked`. See the
[building guide](docs/building.md) for release targets and source builds.

Pick skills from a repository, then list the installed skills. Git sources
require `git` on `PATH`.

```sh
sklz add anthropics/skills
sklz list
```

See the [CLI reference](docs/cli.md) for commands and flags. If another tool
installed your skills, see [adopting existing skills](docs/adopting.md).

## Acknowledgments

- **[Skills](https://github.com/vercel-labs/skills)** by Vercel Labs: the
  original implementation and stimulus
