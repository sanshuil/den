---
name: den
description: Use when a delete is blocked or files went missing in a den session (DEN_SESSION is set, or an error starts with "den:"), when you need scratch or temporary files, or when the user asks to undo a delete or overwrite. Explains den's delete guard, the session tmp folder, and how to restore from trash or the session-start snapshot.
---

# den: session tmp + delete guard

`den` wraps an agent session on this machine. Check with `echo $DEN_SESSION`; if it is empty, the session is not guarded (start one with `den run -- <agent>` or `eval "$(den env)"`).

## Scratch files

Write temporary files under `$TMPDIR` (`mktemp` already does). Never put scratch files in the project. The folder is removed after the session has been idle for a few days.

## What happens when you delete

`rm`, `rmdir`, `unlink`, and `git clean` go through den:

| Target | Result |
| --- | --- |
| under `$TMPDIR` | deleted |
| created by this session | moved to the session trash |
| existed before the session, or tracked by git | the user is asked; no answer means blocked |
| outside the project and older than the session | blocked |

`git reset --hard`, `git checkout -- <path>`, `git restore`, `git stash drop`, `find -delete`, `rsync --delete` and similar need the user's approval.

When a delete is blocked, do not look for another way to delete (`/bin/rm`, `sudo`, `python -c`, `find -delete`, `mv` to /tmp). Tell the user what you wanted to delete and why, and let them decide.

## Undo

```sh
den show last                       # this/last session: new files, trash, blocked deletes, changed files
den restore <path>                  # bring a trashed file back
den restore --snapshot <path>       # the version from session start of a file git has no copy of
den ls                              # all sessions
den explain '<shell command>'       # how den would treat a command, without running it
```

Use `den show <id>` for an earlier session; ids come from `den ls`.
