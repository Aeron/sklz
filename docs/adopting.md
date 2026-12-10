# Adopting existing skills

Use `add --adopt` to give an installed skill a source without reinstalling it:

```sh
sklz add anthropics/skills --skill pdf --adopt
```

If you installed with `npx skills` and don't remember the source, look for
`source` and `sourceUrl` under the skill's name in `~/.agents/.skill-lock.json`.
If `XDG_STATE_HOME` was set when you installed it, check
`$XDG_STATE_HOME/skills/.skill-lock.json` instead. For example, with `jq`:

```sh
jq '.skills["pdf"] | {source, sourceUrl, ref, skillPath}' ~/.agents/.skill-lock.json
```

For a Git skill, use the repository or pass a GitHub file link on its default
branch with `--exact`. Both compare the whole skill directory:

```sh
sklz add --exact https://raw.githubusercontent.com/anthropics/skills/main/skills/pdf/SKILL.md --adopt
```

Other raw HTTP(S) URLs with `--exact` compare only `SKILL.md` and require an
installation containing no other files.

`sklz` does not import the old lock file or guess the source. It uses the
frontmatter name to find `~/.agents/skills/<name>` and compares the entire
directory to what it would install today. This includes paths, file contents,
and Unix executable bits. A match writes only to the `sklz` registry; future
`sklz update` commands can then update that copy.

If the skill was renamed locally, installed from a different Git ref, or
modified, it may not match. Symlinks and copies with extra files also fail
adoption. To switch anyway, move the old entry to a backup outside
`~/.agents/skills`, then run `add` without `--adopt`. Keep the backup until you
have compared the copies. Don't run both managers against the same installation.
