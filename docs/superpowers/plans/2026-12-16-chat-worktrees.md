# Per-chat worktrees Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every chat in a git project runs its agent in its own git worktree and branch, the panels follow the active chat's worktree, and a card merges or discards its work.

**Architecture:** Git plumbing lives in a new `crates/git/src/worktree.rs`. App policy (paths, branch names, local-file seeding, build env, idle pruning, when to create) lives in a new `crates/app/src/chat_worktree.rs`. A chat's worktree is recorded as a `ChatEvent::Worktree` line in its log (not in `Header`, which is written before the worktree exists); `Transcript.worktree` holds the latest. `ChatView` keeps `project` (main root, used for the log header and chat list) apart from `cwd` (where the agent runs) and emits `RootChanged`; `Shell` re-points the file tree, git panel, search and new terminals at `chat.active_root()`.

**Tech Stack:** Rust, GPUI, `git` CLI via `sai_git`'s existing `git()/run()/checked()` helpers.

**Spec:** `docs/superpowers/specs/2026-12-16-chat-worktrees-design.md`

## Global Constraints

- Branch name: `sai/<first 8 chars of chat id>`. Display label: `SAI/<first 4 chars of chat id, uppercase>`.
- Worktree location: `<sai_settings::data_dir()>/worktrees/<project key>/<chat id>`, where project key is the same `<safe-name>-<016x hash>` that `session::path_for` uses. Never inside the repo.
- Branch from the main checkout's current `HEAD`; uncommitted main-checkout changes don't carry over.
- Nothing may delete a worktree or branch with work in it except MERGE (after merging) or DISCARD (after confirmation).
- Worktree creation and seeding run off the UI thread.
- Seeding: copy gitignored files ≤ 1 MiB (`1 << 20`) at the repo top level or under `.vscode/`, `.idea/`, `config/`, or matching `.env*` / `*.local.*` anywhere; link dirs named `node_modules`, `.venv`, `venv`, or the path `vendor/bundle` (symlink on Unix, `mklink /J` junction on Windows); never touch `.git`, never link or copy `target/`.
- `CARGO_TARGET_DIR=<project>/target` for agents and terminals in a worktree when `<project>/Cargo.toml` exists.
- Setting: `[chat] worktrees = true`, label "Run each chat in its own worktree".
- Build and test inside the `fedora44-build` distrobox: `distrobox enter fedora44-build -- bash -c 'cd ~/Documents/GitHub/sai-rs && <cmd>'`. GUI checks only via `scripts/headless.sh`.
- Commits: stage paths explicitly, never `git commit -a`.

## Review Focus

1. `sai/<id>` already exists with commits but its worktree folder was deleted by hand → re-adding checks out the existing branch, never resets it. (Task 1 test `add_reuses_existing_branch`.)
2. Main checkout has uncommitted edits to a file the chat also changed → merge is refused, main checkout and worktree untouched. (Task 1 test `merge_refused_when_main_dirty`.)
3. Project opened in a repo subfolder → worktree at repo root, agent cwd is the same subfolder inside it. (Task 3 test `prepare_maps_subfolder`.)
4. Project folder name with spaces / non-ASCII → worktree path still valid and stable. (Task 3 test `worktree_path_is_safe`.)
5. User sends a second message while the worktree is still being prepared → both are sent, in order. (Task 9 headless check step 3.)

---

### Task 1: Git worktree primitives

**Files:**
- Create: `crates/git/src/worktree.rs`
- Modify: `crates/git/src/lib.rs` (add `mod worktree; pub use worktree::*;`; make `git`, `run`, `checked` `pub(crate)`)
- Test: `crates/git/src/worktree.rs` (`#[cfg(test)] mod tests`, temp repos like `real_repo_roundtrip` in lib.rs)

**Interfaces:**
- Produces:
  - `pub fn head(repo: &Path) -> io::Result<String>` — full sha of `HEAD`.
  - `pub fn worktree_add(repo: &Path, path: &Path, branch: &str) -> io::Result<()>` — runs `worktree prune` first; if `branch` exists, `worktree add <path> <branch>`; else `worktree add -b <branch> <path> HEAD`.
  - `pub fn worktree_remove(repo: &Path, path: &Path) -> io::Result<()>` — `worktree remove --force`, then `worktree prune`; `Ok` if `path` is already gone.
  - `pub fn branch_delete(repo: &Path, branch: &str) -> io::Result<()>` — `branch -D`; `Ok` if it doesn't exist.
  - `pub fn current_branch(dir: &Path) -> Option<String>` — `branch --show-current`, `None` if empty.
  - `pub struct WorkSummary { pub base: String, pub files: Vec<String>, pub added: u32, pub removed: u32 }` with `pub fn is_empty(&self) -> bool` (no files).
  - `pub fn work_since(worktree: &Path, main_head: &str) -> io::Result<WorkSummary>` — `base = merge-base HEAD <main_head>`; tracked changes from `diff --numstat <base>` (working tree vs base, so commits and uncommitted edits together); untracked from `ls-files --others --exclude-standard`, each counted as a file with its line count as `added`. `files` sorted, deduped.
  - `pub fn diff_against(worktree: &Path, base: &str, rel: &str) -> io::Result<String>` — `diff <base> -- <rel>`; if empty and the file is untracked, fall back to `diff_text(worktree, rel, false, true)`.
  - `pub fn commit_all(worktree: &Path, message: &str) -> io::Result<bool>` — `add -A`; commit only if `diff --cached --quiet` reports changes; returns whether it committed.
  - `pub enum MergeOutcome { Merged, Conflict(String), Refused(String) }`
  - `pub fn merge_into(repo: &Path, branch: &str, message: &str) -> io::Result<MergeOutcome>` — `merge --no-ff -m <message> <branch>` in `repo`; on failure, if `rev-parse -q --verify MERGE_HEAD` succeeds run `merge --abort` and return `Conflict(output)`, else `Refused(stderr)`.

- [ ] **Step 1: Write the failing tests** (helper `fn repo() -> (TempDir, PathBuf)` that inits `-b main`, sets `user.name`/`user.email`, commits `a.txt = "one\n"`; use whatever temp-dir approach `real_repo_roundtrip` uses)

```rust
#[test] fn add_creates_branch_from_head() {
    // worktree_add(repo, wt, "sai/abc"); wt/a.txt == "one\n"; current_branch(wt) == Some("sai/abc")
}
#[test] fn add_reuses_existing_branch() {
    // add, commit b.txt in wt, worktree_remove (branch kept), add again at same path:
    // wt/b.txt exists; head(wt) unchanged from before removal
}
#[test] fn remove_and_delete_are_idempotent() {
    // worktree_remove on missing path -> Ok; branch_delete on missing branch -> Ok
}
#[test] fn work_since_counts_commits_edits_and_untracked() {
    // in wt: commit c.txt (2 lines), edit a.txt (+1 line), create new.txt (3 lines, untracked)
    // s = work_since(wt, &head(repo)); s.files == ["a.txt","c.txt","new.txt"]; s.added == 6; s.removed == 0
    // fresh worktree: work_since(...).is_empty()
}
#[test] fn work_since_ignores_main_moving_on() {
    // commit z.txt on main after creating wt; work_since(wt, &head(repo)).is_empty()
}
#[test] fn merge_brings_work_into_main() {
    // edit in wt; commit_all(wt,"m") == true; merge_into(repo,"sai/abc","Merge chat") == Merged; repo/a.txt has edit
}
#[test] fn merge_conflict_aborts_cleanly() {
    // conflicting commits to a.txt on both sides -> Conflict(_); repo status clean; no MERGE_HEAD
}
#[test] fn merge_refused_when_main_dirty() {
    // wt commits edit to a.txt; repo has uncommitted edit to a.txt -> Refused(_);
    // repo/a.txt still has the uncommitted edit; head(repo) unchanged
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p sai-git worktree` → FAIL (functions not defined).

- [ ] **Step 3: Implement the functions above in `crates/git/src/worktree.rs`**

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p sai-git` → all PASS (existing tests too).

- [ ] **Step 5: Commit**

```bash
git add crates/git/src/worktree.rs crates/git/src/lib.rs
git commit -m "git: worktree, work summary and merge primitives"
```

---

### Task 2: Record a chat's worktree in its log

**Files:**
- Modify: `crates/chat/src/event.rs` (new variant + struct)
- Modify: `crates/chat/src/transcript.rs` (field + `apply` arm)
- Test: `crates/chat/src/log.rs` tests

**Interfaces:**
- Produces:
  - `#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)] pub struct WorktreeRef { pub path: PathBuf, pub branch: String }` in `event.rs`, re-exported where `ChatEvent` is.
  - `ChatEvent::Worktree { path: PathBuf, branch: String }` (serialized `"kind":"worktree"`).
  - `Transcript.worktree: Option<WorktreeRef>` — set by the latest `Worktree` event; adds no `Item`.

- [ ] **Step 1: Write the failing test** in `log.rs` tests

```rust
#[test] fn worktree_event_survives_reload() {
    // create log, record User{"hi"}, record Worktree{path:"/w/1", branch:"sai/1"},
    // record Worktree{path:"/w/2", branch:"sai/1"}
    // let (_, t) = load(path); t.worktree == Some(WorktreeRef{path:"/w/2".into(), branch:"sai/1".into()})
    // t.items.len() == 1  (only the user message)
}
#[test] fn old_logs_have_no_worktree() { /* log without the event -> t.worktree == None */ }
```

- [ ] **Step 2: Run** `cargo test -p sai-chat worktree` → FAIL.
- [ ] **Step 3: Add the variant, struct, field and `apply` arm.** Fix any exhaustive matches on `ChatEvent` elsewhere (`grep -rn "ChatEvent::Exited" crates/`) by ignoring the new variant.
- [ ] **Step 4: Run** `cargo test -p sai-chat` → PASS; `cargo check --workspace` → clean.
- [ ] **Step 5: Commit** `git add crates/chat/src/event.rs crates/chat/src/transcript.rs crates/chat/src/log.rs` + any match fixes; message `chat: record a chat's worktree in its log`.

---

### Task 3: Worktree policy module

**Files:**
- Create: `crates/app/src/chat_worktree.rs` (register `mod chat_worktree;` in `main.rs`)
- Modify: `crates/app/src/session.rs` (extract `pub fn project_key(root: &Path) -> String` from `path_for`, which then uses it)
- Test: `crates/app/src/chat_worktree.rs` tests

**Interfaces:**
- Consumes: Task 1 functions; `sai_chat::WorktreeRef` (Task 2).
- Produces:
  - `pub fn worktrees_root() -> PathBuf` — `data_dir().join("worktrees")`.
  - `pub fn worktree_path(repo: &Path, chat_id: &str) -> PathBuf` — `worktrees_root()/<project_key(repo)>/<chat_id>`.
  - `pub fn branch_name(chat_id: &str) -> String` / `pub fn branch_label(chat_id: &str) -> String`.
  - `pub fn tab_tag(path: &Path) -> Option<String>` — `Some(branch_label(<chat id dir>))` when `path` is under `worktrees_root()`.
  - `pub fn cwd_in(project: &Path, worktree: &Path) -> PathBuf` — `worktree.join(project.strip_prefix(repo_root(project)))`, or `worktree` if not under it.
  - `pub struct Prepared { pub path: PathBuf, pub branch: String, pub cwd: PathBuf }`
  - `pub fn prepare(project: &Path, chat_id: &str, at: Option<&Path>) -> io::Result<Prepared>` — `repo_root(project)` or `Err(NotFound, "not a git repository")`; `path = at` or `worktree_path(repo, chat_id)`; `create_dir_all(parent)`; `worktree_add`; `seed_local_files(&repo, &path)` (errors ignored per file); `cwd = cwd_in(project, &path)`.
  - `pub fn seed_local_files(main: &Path, wt: &Path) -> io::Result<()>` — candidates from `git ls-files --others --ignored --exclude-standard --directory` run in `main`; rules from Global Constraints. Skip entries already present in `wt`.
  - `pub fn build_env(project: &Path) -> Vec<(String, String)>` — `[("CARGO_TARGET_DIR", project/target)]` if `project/Cargo.toml` exists, else empty.
  - `#[derive(Debug, PartialEq)] pub enum Plan { Use(PathBuf), Create(Option<PathBuf>), MainRoot }`
  - `pub fn plan(enabled: bool, recorded: Option<&WorktreeRef>, has_user_messages: bool) -> Plan` — recorded & dir exists → `Use(path)`; recorded & missing → `Create(Some(path))` (regardless of `enabled`, so resume keeps its folder); no record & `has_user_messages` → `MainRoot` (chats from before the feature, or whose creation failed); no record & `enabled` → `Create(None)`; else `MainRoot`.
  - `pub fn prune_idle(project: &Path, keep: &HashSet<String>) -> usize` — for each dir in `worktrees_root()/<project_key(repo)>/` whose name isn't in `keep`: if `work_since(dir, &head(repo))?.is_empty()`, `worktree_remove` + `branch_delete(current_branch(dir))`; returns how many removed; any error skips that dir.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn names() {
    assert_eq!(branch_name("3f2a1b9c-aaaa"), "sai/3f2a1b9c");
    assert_eq!(branch_label("3f2a1b9c-aaaa"), "SAI/3F2A");
}
#[test] fn worktree_path_is_safe() {
    // worktree_path("/home/u/my app ü", "id") starts with worktrees_root(), last component "id",
    // project dir component has only [A-Za-z0-9_-]; same input twice -> same path
}
#[test] fn tab_tag_only_under_worktrees() {
    // tab_tag(worktree_path(repo,"3f2a1b9c").join("src/x.rs")) == Some("SAI/3F2A"); tab_tag("/tmp/x.rs") == None
}
#[test] fn plan_rules() {
    // (true, None, false) -> Create(None); (true, None, true) -> MainRoot; (false, None, false) -> MainRoot
    // recorded existing dir -> Use(dir); recorded missing dir with enabled=false -> Create(Some(dir))
}
#[test] fn prepare_maps_subfolder() {
    // repo with sub/ committed; prepare(repo/sub, "id", Some(tmp/wt)) -> cwd == tmp/wt/sub, branch "sai/id"
}
#[test] fn prepare_fails_outside_git() { /* plain temp dir -> Err */ }
#[test] fn seeds_config_and_links_deps() {
    // .gitignore: ".env\nnode_modules/\ntarget/\nbig.bin\n"; files .env, node_modules/p/i.js, target/x, big.bin (2 MiB)
    // after prepare: wt/.env copied (regular file), wt/node_modules is a symlink to repo/node_modules,
    // wt/target absent, wt/big.bin absent
}
#[test] fn prune_keeps_work() {
    // two worktrees: one clean, one with an uncommitted edit; prune_idle(repo, &empty) == 1;
    // clean one and its branch gone, dirty one intact
}
#[test] fn build_env_only_for_cargo() { /* with Cargo.toml -> CARGO_TARGET_DIR=<p>/target; without -> empty */ }
```

Tests that touch `worktrees_root()` set `XDG_DATA_HOME` to a temp dir (or however `sai_settings::data_dir` is overridden in existing tests); `prepare` tests pass `at` explicitly.

- [ ] **Step 2: Run** `cargo test -p sai-app chat_worktree` → FAIL.
- [ ] **Step 3: Implement.** Windows link: `cmd /C mklink /J <dst> <src>`; Unix: `std::os::unix::fs::symlink`.
- [ ] **Step 4: Run** `cargo test -p sai-app chat_worktree session` → PASS.
- [ ] **Step 5: Commit** `git add crates/app/src/chat_worktree.rs crates/app/src/session.rs crates/app/src/main.rs`; message `app: worktree policy (paths, seeding, build env, pruning)`.

---

### Task 4: Pass extra environment to agents and terminals

**Files:**
- Modify: `crates/chat/src/providers/mod.rs` (`StartOptions.env: Vec<(String, String)>`)
- Modify: `crates/chat/src/providers/{claude,codex,antigravity}.rs` (append `opts.env` to the env given to `Process::spawn`)
- Modify: `crates/terminal/src/lib.rs` (`Terminal::spawn` gains `extra_env: &[(String, String)]`, inserted into its `env` map)
- Modify: `crates/app/src/terminal_view.rs` (`TerminalView::new(cwd: PathBuf, env: Vec<(String, String)>, cx)`), and its callers in `shell.rs` (pass `Vec::new()` for now)
- Test: `crates/terminal/src/lib.rs` tests

**Interfaces:**
- Produces: `StartOptions.env`; `Terminal::spawn(cwd, shell, cols, rows, extra_env)`; `TerminalView::new(cwd, env, cx)`.

- [ ] **Step 1: Write the failing test** next to the existing spawn test (line ~808): spawn `/bin/sh` with `extra_env = [("SAI_T","42")]`, write `echo $SAI_T\n`, assert output contains `42` (reuse that test's read loop).
- [ ] **Step 2: Run** `cargo test -p sai-terminal` → FAIL (arity).
- [ ] **Step 3: Implement**; update all `StartOptions { .. }` literals (`chat_view.rs` `ensure_session`, tests) with `env: Vec::new()`.
- [ ] **Step 4: Run** `cargo test -p sai-terminal -p sai-chat && cargo check --workspace` → PASS/clean.
- [ ] **Step 5: Commit** the touched files; message `chat, terminal: pass extra environment through`.

---

### Task 5: Chats run in their worktree

**Files:**
- Modify: `crates/settings/src/lib.rs` (`Chat.worktrees: bool`, default `true`; template line `worktrees = true     # run each chat in its own git worktree` after `auto_title`)
- Modify: `crates/app/src/settings_pane/fields.rs` (field `("chat", "worktrees", "Run each chat in its own worktree", Kind::Toggle)` after `auto_title`, plus getter/setter arms mirroring `auto_title`)
- Modify: `crates/app/src/chat_view.rs`
- Test: `crates/settings/src/lib.rs` tests

**Interfaces:**
- Consumes: Task 2 `Transcript.worktree`, `ChatEvent::Worktree`; Task 3 `plan`, `prepare`, `cwd_in`, `build_env`; Task 4 `StartOptions.env`.
- Produces (used by Tasks 6–7):
  - `ChatView.project: PathBuf` — the `cwd` passed to `ChatView::new`; `ensure_log` writes it as `Header.project`.
  - `ChatViewEvent::RootChanged`
  - `pub fn active_root(&self) -> &Path` — `self.cwd`.
  - `pub fn worktree_branch(&self) -> Option<&str>` — branch of `transcript.worktree` when its path exists on disk.
  - `pub fn worktree_dir(&self) -> Option<&Path>` — same condition, the path.
  - `pub fn project(&self) -> &Path`.
  - `fn set_cwd(&mut self, cwd: PathBuf, cx)` — no-op if equal; else sets it, `stop_session()` if not busy, emits `RootChanged`.

- [ ] **Step 1: Write the failing test** in settings: default `Chat` has `worktrees == true`; a TOML without the key parses with `worktrees == true`.
- [ ] **Step 2: Run** `cargo test -p sai-settings` → FAIL.
- [ ] **Step 3: Add the setting and pane field**; run `cargo test -p sai-settings` → PASS.
- [ ] **Step 4: Wire `ChatView`:**
  - `new_chat`: cwd back to `project` via `set_cwd`.
  - `open_saved` / `unpark`: `project = header.project` (open_saved) and cwd from `transcript.worktree` → `cwd_in(project, path)` if the dir exists, else `project`; emit `RootChanged`.
  - `send_text`: before `ensure_session`, compute `plan(settings.chat.worktrees, transcript.worktree.as_ref(), has_user_messages)`. `Use(p)` → `set_cwd(cwd_in(project,p))`. `Create(at)` → set `preparing: Option<Vec<String>> = Some(vec![text])`, spawn `prepare(project, chat_id, at)` on the background executor, return. On completion: `Ok(p)` → `set_cwd(p.cwd)`, `ensure_log()`, `push_local(ChatEvent::Worktree{path:p.path, branch:p.branch})`; `Err(e)` → `push_local(Notice{"Running in the project folder: {e}"})`. Then take `preparing`: send the first text via `send_text` (plan now returns `Use`/`MainRoot`), push the rest onto `queued`.
  - `submit`: while `preparing.is_some()`, push text onto it and return.
  - `ensure_session`: `env = if cwd != project { build_env(&project) } else { vec![] }`.
- [ ] **Step 5: Verify** `cargo test -p sai-app && cargo clippy --workspace -- -D warnings` → PASS/clean.
- [ ] **Step 6: Commit** settings, fields.rs, chat_view.rs; message `chat: run each chat in its own worktree`.

---

### Task 6: Panels follow the active chat

**Files:**
- Modify: `crates/app/src/shell.rs`, `crates/app/src/git_panel.rs`, `crates/app/src/file_tree.rs`

**Interfaces:**
- Consumes: Task 5 `RootChanged`, `active_root`, `worktree_branch`, `worktree_dir`, `project`; Task 3 `branch_label`, `tab_tag`, `build_env`; Task 4 `TerminalView::new(cwd, env, cx)`.
- Produces:
  - `GitPanel::set_cwd(&mut self, cwd: PathBuf, cx)` — sets `self.cwd`; replaces the selected repo with `repo_root(&cwd)`.
  - `FileTree::set_root(&mut self, root: PathBuf)` — clears `cache`, remaps `expanded`/`collapsed` entries under the old root to the new root.
  - `Shell.active_root: PathBuf` and `fn set_active_root(&mut self, root: PathBuf, cx)` — no-op if equal; `tree.set_root`, `git.set_cwd`, `search.set_roots(tree.all_folders())`, `cx.notify()`. `Shell.root` (session key, canvas dir, chat-list filter) is unchanged.

- [ ] **Step 1:** Subscribe to `ChatViewEvent::RootChanged` next to the existing `TitleChanged` arm (shell.rs:304) → `set_active_root(chat.active_root().to_path_buf())`.
- [ ] **Step 2:** `new_terminal` (shell.rs:970): `TerminalView::new(self.active_root.clone(), env, cx)` with `env = build_env(&self.root)` when `active_root != root`.
- [ ] **Step 3:** `title_bar` (shell.rs:1451): when `chat.worktree_dir()` is `Some`, a chip after the project name with `branch_label(chat_id)` — uppercase mono, hairline border, 0–2 px radius, muted text.
- [ ] **Step 4:** `Tab` label (shell.rs:50): for `Tab::Editor` with a path where `tab_tag(path)` is `Some(tag)`, render `"{tag} · {title}"`.
- [ ] **Step 5: Verify** `cargo clippy --workspace -- -D warnings && cargo test --workspace` → clean/PASS.
- [ ] **Step 6: Commit** the three files; message `shell: panels follow the active chat's worktree`.

---

### Task 7: Merge / discard card

**Files:**
- Modify: `crates/app/src/chat_view.rs` (card, merge, discard, work refresh)
- Modify: `crates/app/src/diff_view.rs` (base mode)
- Modify: `crates/app/src/shell.rs` (picker, dirty check, confirm)
- Test: `crates/app/src/chat_view.rs` tests

**Interfaces:**
- Consumes: Task 1 `head`, `work_since`, `WorkSummary`, `diff_against`, `commit_all`, `merge_into`, `MergeOutcome`, `worktree_remove`, `branch_delete`, `status`; Task 5 accessors.
- Produces:
  - `pub enum WorktreeAction { Diff, Merge, Discard }`; `ChatViewEvent::Worktree(WorktreeAction)`.
  - `ChatView.work: Option<WorkSummary>`; `fn refresh_work(&mut self, cx)` — background `work_since(dir, &head(repo_root(project)))`; called after `TurnDone` on the visible chat, on `RootChanged`, and after merge/discard.
  - `pub fn work(&self) -> Option<&WorkSummary>`.
  - `fn card_line(label: &str, w: &WorkSummary) -> String` → `"SAI/3F2A  4 files  +120 −18"` (`1 file` singular; U+2212 minus).
  - `pub fn merge(&mut self, cx)` / `pub fn discard(&mut self, cx)`.
  - `pub fn notice(&mut self, text: String, cx)` — `push_local(ChatEvent::Notice{text})`.
  - `DiffView::against(root: PathBuf, path: PathBuf, base: String) -> Self` — reload uses `diff_against`; hunk staging hidden; title `"Δ {name} (chat)"`.
  - `PickerKind::WorktreeFiles(PathBuf /*worktree*/, String /*base*/, Vec<String>)`.

- [ ] **Step 1: Write the failing test**

```rust
#[test] fn card_line_format() {
    let w = WorkSummary { base: "b".into(), files: vec!["a".into(); 4], added: 120, removed: 18 };
    assert_eq!(card_line("SAI/3F2A", &w), "SAI/3F2A  4 files  +120 −18");
    let one = WorkSummary { files: vec!["a".into()], added: 1, removed: 0, ..w };
    assert_eq!(card_line("SAI/3F2A", &one), "SAI/3F2A  1 file  +1 −0");
}
```

- [ ] **Step 2: Run** `cargo test -p sai-app card_line` → FAIL.
- [ ] **Step 3: Card.** Render above the composer when `worktree_dir()` is `Some` and `work` is non-empty: `card_line` text plus keycap-style `[DIFF] [MERGE] [DISCARD]` buttons emitting `ChatViewEvent::Worktree(..)`; MERGE/DISCARD disabled while `transcript.busy` or `preparing`.
- [ ] **Step 4: `merge`.** `stop_session()`; background: `commit_all(dir, title)` → `merge_into(repo, branch, "Merge chat: {title}")` → on `Merged`, `worktree_remove` + `branch_delete`. Notices (exact copy):
  - Merged: `Merged {label} into {main branch}.`
  - Conflict: `{label} conflicts with {main branch}; nothing changed. Ask the agent to rebase onto {main branch}, then merge again.`
  - Refused(e): `Couldn't merge {label}: {e}`
  Then `set_cwd(project)`, `work = None`, `refresh_work`.
- [ ] **Step 5: `discard`.** `stop_session()`; background `worktree_remove` + `branch_delete`; notice `Discarded {label}.`; `set_cwd(project)`; `work = None`.
- [ ] **Step 6: Shell handlers.**
  - `Diff` → open picker `WorktreeFiles(dir, work.base, work.files)`; selecting opens `DiffView::against(dir, dir.join(file), base)` as a tab.
  - `Merge` / `Discard` → if any `Tab::Editor` is dirty with a path under `worktree_dir()`: `chat.notice("Save or revert your edits in {label} first.")` and stop. Discard then `window.prompt(PromptLevel::Warning, "Discard this chat's changes?", Some("Deletes branch {branch} and its worktree. This can't be undone."), &["Discard", "Cancel"])`; only answer 0 proceeds.
- [ ] **Step 7: Verify** `cargo test -p sai-app && cargo clippy --workspace -- -D warnings` → PASS/clean.
- [ ] **Step 8: Commit** the three files; message `chat: merge or discard a chat's worktree`.

---

### Task 8: Prune idle worktrees on project open

**Files:**
- Modify: `crates/app/src/shell.rs` (`Shell::new`, after session restore)

**Interfaces:**
- Consumes: Task 3 `prune_idle`.

- [ ] **Step 1:** In `Shell::new`, spawn on the background executor `prune_idle(&root, &keep)` where `keep` holds the chat id restored from the session (it's about to be shown). Ignore the count.
- [ ] **Step 2: Verify** `cargo check --workspace` clean; covered by Task 3's `prune_keeps_work`.
- [ ] **Step 3: Commit** `shell.rs`; message `shell: prune idle chat worktrees on open`.

---

### Task 9: End-to-end check on the hidden display

- [ ] **Step 1:** Build: `cargo build -j 4` in the distrobox. Make a scratch repo `/tmp/wt-demo` (git init, one commit, `.env` gitignored, `Cargo.toml` present).
- [ ] **Step 2:** `scripts/headless.sh start /tmp/wt-demo`; send "create hello.txt containing hi". Expect: `git -C /tmp/wt-demo worktree list` shows a `sai/…` worktree under `/tmp/sai-data2/sai-rs/worktrees/`; `.env` is present in it; titlebar chip visible (`shot`); file tree shows `hello.txt`; `/tmp/wt-demo/hello.txt` does not exist.
- [ ] **Step 3:** New chat; type two messages back to back before the first reply. Expect both appear and are answered in order (Review Focus 5); a second worktree exists.
- [ ] **Step 4:** Switch between the chats: file tree and chip follow. Click MERGE on the first: `/tmp/wt-demo/hello.txt` exists, its worktree and branch are gone, notice shown. DISCARD on the second after confirming: worktree and branch gone.
- [ ] **Step 5:** Restart the app with a chat whose worktree is clean: it's pruned; sending a message in that chat recreates it at the same path and the Claude session resumes (agent remembers earlier context).
- [ ] **Step 6:** `scripts/headless.sh stop`; `nice -n 19 python3 -I ~/.claude/scripts/cargo-trim.py ~/Documents/GitHub/sai-rs`.
