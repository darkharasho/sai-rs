# Per-chat worktrees — design

## Intent

Several chats should be able to work on the same project at once without
stepping on each other's files, the way delta.dev does it. Each chat gets its
own git worktree and branch automatically. The user never names a branch or
picks a folder: the worktree is invisible plumbing, and what they see is the
chat's work and a way to merge or discard it.

## Goals

- Every chat in a git project runs its agent in its own worktree on its own
  branch, for all three providers (Claude, Codex, Antigravity).
- While looking at a chat, the file tree, editor, git panel, search and new
  terminals show that chat's worktree, so the user can read and tweak the
  agent's edits live.
- Merge or discard a chat's work with one click.
- Resuming an old chat puts the agent back in the same worktree.

## Non-goals

- Pushing branches or opening PRs from the merge flow (can come later).
- Worktrees for projects that aren't git repos.
- Using the CLIs' own `--worktree` flags.
- Managing worktrees the user made by hand.

## Anti-goals

- Lost work. No path may delete a worktree that has uncommitted or unmerged
  changes without the user explicitly choosing discard.
- Worktree noise in the user's project: nothing inside the repo folder, nothing
  in `git status`, no branch-name prompts.
- A slower first message. Creating the worktree must not noticeably delay it.

## Constraints

- Claude keys saved sessions by working directory, so a chat's worktree path
  must stay fixed for its whole life (resume depends on it).
- The chat list filters by `Header.project == shell.root`
  (`shell.rs` `chat_list`), so `project` must stay the main checkout's root.
- Rust projects: each worktree building its own `target/` costs gigabytes.
- Must work on Linux, macOS and Windows (paths, `git` on PATH).

## Approaches

1. **sai-rs creates the worktree and starts every CLI inside it** — uniform
   across providers, sai-rs owns the path, so merge/discard/cleanup/resume are
   under our control. ~100 lines of git plumbing. **Chosen.**
2. **Pass each CLI's own `--worktree` flag** — less code for Claude and Codex,
   but Antigravity has no such flag (needs approach 1 anyway), sai-rs would
   have to discover where each CLI put its worktree, and merge/cleanup would
   depend on each CLI's conventions. Rejected.

For what the panels show: **follow the active chat's worktree** (chosen) vs.
always show the main checkout (cheaper, but the agent's edits are invisible
until merged).

## The design

### Lifecycle

- **Created** on the chat's first sent message, not when an empty chat opens.
  Branched from the main checkout's current `HEAD`. Uncommitted changes in the
  main checkout do not carry over.
- **Branch:** `sai/<first 8 chars of chat id>`.
- **Location:** `<data dir>/worktrees/<project-name>-<hash of root>/<chat id>`
  (same naming idea as `session::path_for`), never inside the repo.
- **Non-git project, or `git worktree add` fails:** the chat runs in the
  project root as today, and the failure is shown once as a muted line in the
  chat. The chat still works.
- **Removed** after merge or discard: `git worktree remove` plus
  `git branch -D`. If the folder is already gone, `git worktree prune`.

### Chat log

`Header` is unchanged and `project` stays the main root. Because the header is
written before the worktree exists, the worktree is recorded as a
`ChatEvent::Worktree { path, branch }` line once it exists; loading a log takes
the last one. Old logs simply have none. The chat's `cwd` (used by `StartOptions`, park/unpark, resume) becomes the
worktree path when present.

### Panels follow the active chat

The Shell gets an "active root": the active chat's worktree, or the project
root if it has none. When the active chat changes (switch, new chat, worktree
created) the Shell re-points the file tree, git panel, search panel and new
terminals at the active root. Existing terminals stay where they are.

Editor tabs: open tabs belong to the root they were opened under. Switching
chats keeps tabs, but a tab whose file is under another chat's worktree shows
that worktree's branch label in the tab, so the user can tell. Tabs restored
from a session keep their absolute paths.

The titlebar shows a small branch label (e.g. `SAI/3F2A`, uppercase mono,
hairline border) when the active root is a worktree. Nothing otherwise.

The session file (`session::save`) stays keyed by the main project root.

### Merge / discard card

When a chat's worktree has changes compared with where it branched (commits
on its branch or uncommitted edits), a compact card sits above the composer:

```
SAI/3F2A  4 files  +120 −18      [DIFF] [MERGE] [DISCARD]
```

- **DIFF** opens the existing diff view against the merge base.
- **MERGE:** commit any uncommitted edits on the chat branch (message: the
  chat's title), then merge the branch into whatever branch the main checkout
  has checked out (`git merge --no-ff` run in the main checkout). On conflict:
  `git merge --abort`, nothing changes, and the chat shows a line saying so —
  the user can ask the agent to rebase/fix in its worktree and try again. If
  the main checkout has uncommitted changes touching the same files, the merge
  is refused with the same kind of message.
- **DISCARD** asks for confirmation once (it destroys work), then removes the
  worktree and branch.
- After either, the chat continues in the main project root if the user keeps
  talking (a new worktree is made on its next message).
- MERGE and DISCARD are disabled while the agent is mid-turn.

### Untracked local files

A fresh worktree only has tracked files. Right after `git worktree add`, before
the agent starts:

- **Copy** gitignored *files* under 1 MB at the repo top level and inside
  config-style folders (`.env*`, `*.local.*`, `.vscode/`, `.idea/`, `config/`).
  Never copy anything in `.git`.
- **Link** heavy dependency folders to the main checkout's copy:
  `node_modules`, `.venv`/`venv`, `vendor/bundle` (symlink on Unix, directory
  junction on Windows, which needs no admin rights). Accepted trade-off: an
  agent installing packages changes the main checkout's copy too.
- `target/` is not linked; it's handled by `CARGO_TARGET_DIR` below.
- This runs off the UI thread and must finish within the "no slower first
  message" anti-goal; skip a file rather than block on it.

The exact pattern list is left to the builder, within these rules.

### Shared Rust build folder

If the project has a `Cargo.toml` at its root, chats in worktrees start with
`CARGO_TARGET_DIR` pointing at the main checkout's `target/`, so builds are
shared and incremental. Applies to the agent process and terminals opened in
the worktree.

### `crates/git` additions

`worktree_add(repo, path, branch, base)`, `worktree_remove(repo, path)`,
`branch_delete(repo, name)`, `merge_base`, `has_changes(worktree, base)`,
`merge(repo, branch)` with abort-on-conflict. Each a thin wrapper over the
`git` CLI like the existing functions, with unit tests against a temp repo.

### Decisions from the builder check (calls made by the designer, marked for review)

- **Chats from before this feature** (history, no worktree) stay in the
  project root for good, so their provider sessions still resume. *(call)*
- **After MERGE/DISCARD** the agent never runs in the main root: the next
  message recreates the worktree at the *same path* with the same branch name
  from the new HEAD, so resume keeps working. *(call)*
- **Idle cleanup:** at startup, worktrees with no changes against their base
  and no running agent are removed (branch too); they are recreated at the
  same path on the chat's next message. Worktrees with changes are never
  removed automatically. *(call)*
- **Opt-out:** one global setting, "Run each chat in its own worktree",
  default on. No per-chat toggle. *(call)*
- **DIFF** opens a list of files changed since the merge base (commits and
  uncommitted edits together); each opens in `DiffView`, which gains a
  base-ref mode. *(call)*
- **Project opened in a repo subfolder:** the worktree is made at the repo
  root, and the chat's cwd is the worktree plus the same relative subfolder.
  Panels map the same way. *(call)*
- **Extra workspace folders** are not isolated; the agent edits them in place
  as today. Out of scope. *(call)*
- **Unsaved editor changes** to files in a chat's worktree block MERGE and
  DISCARD with a message asking to save or revert first. *(call)*
- **Shared `target/`** is kept despite cargo's build lock serialising
  concurrent builds and branches invalidating each other's cache: a full
  `target/` per chat costs gigabytes, and the disk has filled before. *(call)*

## Left to the builder

- Exact UI wiring for re-pointing panels (rebuild vs. a `set_root` method).
- Whether worktree creation runs on a background task with the first message
  queued until it finishes (it must not block the UI thread).
- Diff card refresh cadence (on turn end and on focus is enough).
- Test strategy beyond the git unit tests; GUI checks only on hidden Xvfb via
  `scripts/headless.sh`.
