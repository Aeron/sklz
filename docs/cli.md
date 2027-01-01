# CLI reference

Sklz manages skills in `~/.agents/skills`. It records the source and
fingerprint of each managed skill in `~/.agents/sklz.toml`.

See [building and releases](building.md) for release targets and source
builds. To register skills another tool installed, see
[adopting existing skills](adopting.md).

## Options

Run `sklz --help` for usage or `sklz <command> --help` for command options.

| Flag | Description |
|---|---|
| `-h`, `--help` | Prints help |
| `-V`, `--version` | Prints the version. Use on `sklz`, not on a subcommand. |

## Commands

```text
sklz <COMMAND>
```

| Command | Description |
|---|---|
| [`add`](#add) | Installs or adopts skills |
| [`list`](#list), `ls` | Lists installed skills and whether Sklz manages them |
| [`remove`](#remove), `rm` | Removes managed skills |
| [`update`](#update), `up` | Updates managed skills |

With no command, `sklz` prints usage and exits.

A picker opens only if both stdin and stderr are terminals. Use the arrow
keys to move, Space to toggle a skill, Enter to confirm, and Esc to cancel.

By default, Sklz uses color only on streams connected to a color-capable
terminal. Set `NO_COLOR=1` or `CLICOLOR=0` to disable automatic color.

### `add`

Plain `add` never replaces an existing skill. If a batch fails, Sklz keeps
any skills it already installed or adopted.

```text
sklz add <SOURCE> [--all | --skill <NAME> ... | --exact] [--adopt]
```

| Argument | Kind | Description |
|---|---|---|
| `SOURCE` | positional, required | Git repository, or a `SKILL.md` URL with `--exact` |
| `--all` | presence flag | Selects every valid skill in the repository |
| `--skill <NAME>` | flag, repeatable | Selects a skill by its exact `name` in `SKILL.md` frontmatter |
| `--exact` | presence flag | Selects one skill by its `SKILL.md` URL |
| `--adopt` | presence flag | Registers a matching unmanaged installation without rewriting its files |

#### Git repositories

Pass GitHub `owner/repo`, an HTTPS or SSH Git URL, or an explicit local Git
path such as `./my-skills` or `/path/to/my-skills`. Sklz uses `git` on `PATH`
to clone the default branch.

Sklz checks the top-level `skills/` directory first and looks in the rest of
the repository for other names. It rejects duplicate matches for a selected
name. It copies skill directories without Git metadata and does not fetch
submodules. Sklz rejects skill directories that contain symlinks.

Without a selector, Sklz uses the only valid skill or opens a picker if it
finds several. The install picker shows already installed skills but does
not let you select them. The adoption picker offers installed, unmanaged
skill directories only, not symlinks. In scripts, use `--skill` or `--all`.

```sh
sklz add anthropics/skills --skill frontend-design --skill skill-creator
sklz add vercel-labs/agent-skills --all
```

#### File URLs

With `--exact`, Sklz uses Git if a GitHub HTTPS `raw` or `blob` URL points to
`SKILL.md` on the default branch and has no query string. It tracks the whole
skill directory. A standalone raw HTTP(S) URL tracks only `SKILL.md`.

For other GitHub refs, pass a raw URL rather than a `blob` page. Sklz tracks
only `SKILL.md` for those refs. A raw URL with a full commit hash or an
explicit `refs/tags/...` ref needs no Git. Sklz may use Git to check whether
other raw GitHub URLs point to the default branch.

```sh
sklz add --exact https://raw.githubusercontent.com/anthropics/skills/main/skills/pdf/SKILL.md
```

You can use `--adopt` with either source. See
[adopting existing skills](adopting.md) for what must match.

### `list`

`list` includes directories and symlinks to directories with a `SKILL.md`
file at the root. It sorts by directory name and prints the name,
`(managed)` or `(unmanaged)`, and the local directory path. When stdout is
connected to a terminal, Sklz aligns the columns. Otherwise, it writes
three tab-separated fields with no header. Sklz escapes tabs and newlines
in names and paths.

If no skills are installed, Sklz prints a notice to stderr and leaves
stdout empty. It does not read the skill files or change the registry.
`ls` is an alias.

```sh
sklz list
```

### `remove`

`remove` deletes a managed skill and its registry entry if the installed
files match the registry. If the skill directory is missing, Sklz deletes
only the entry. If the filesystem finds a directory with different spelling,
Sklz leaves both the files and the entry alone. It also leaves unmanaged
skills and local edits alone. If a removal fails, Sklz stops without undoing
earlier removals. `rm` is an alias.

```text
sklz remove [NAME]
```

| Argument | Kind | Description |
|---|---|---|
| `NAME` | positional | Exact name of one managed skill. Omit to pick managed skills in a terminal. |

```sh
sklz remove frontend-design
sklz remove
```

### `update`

`update` checks the sources in the registry. Sklz clones each Git repository
at most once per run. For remote repositories, it uses sparse checkout when
it can limit the checkout to the selected skill directories. Servers without
Git object filtering may still send the full snapshot. Sklz replaces a skill
only if the installed directory name and contents match the registry. It does
not reinstall missing local copies. If a skill's path or name changes upstream,
Sklz leaves the installed copy alone. If an update fails, Sklz checks the
remaining skills and exits with a nonzero status.

```text
sklz update [NAME | --select]
```

| Argument | Kind | Description |
|---|---|---|
| `NAME` | positional | Exact name of one managed skill |
| `--select` | presence flag | Picks managed skills to update in a terminal. Use without `NAME`. |

Without a name or `--select`, Sklz checks every managed skill. When stderr
is a terminal, Sklz reports how many skills it will check before fetching.

Sklz writes `UPD NAME` to stdout for each changed skill and `NOP NAME`
for each unchanged skill. It writes `ERR NAME: REASON` to stderr for each
failed check. If there are no managed skills, Sklz prints a notice to
stderr and leaves stdout empty.

```sh
sklz update frontend-design
sklz update --select
sklz update
```

## Registry and recovery

Sklz stores source URLs in plain text. Do not pass URLs containing
credentials. Install only skills you trust.

If a command stops during a file change, the next command that opens the
store for writing checks the registry. If the registry already records the
change, Sklz finishes cleanup. Otherwise, it rolls back the change. If
recovery fails, Sklz prints the path to the recovery files.

The store lock coordinates Sklz commands only. Do not edit skill files
during an update or removal. A write through an open file handle can bypass
the final check for local edits.
