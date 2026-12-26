# Swarm: hand chats to your other computers

## Why

darkharasho now has several desktops (titan, venus, and this one) on
different OSes and with different power. An agent in sai-rs should be able to
hand a piece of work to whichever machine suits it — a Windows-only build to
the Windows box, a heavy refactor to the big machine, a quick check to
whichever is idle — run several at once, and bring the results back.

This is the link spec's phase 4 (agent-to-agent,
`2026-12-22-sai-link-design.md` §5) plus a layer that picks the machine.
The user asked to dive in without a design round; the calls below are mine.

## Goals

- Pair two computers once; either can then send work to the other.
- Each owner decides, per paired computer, whether its agents may start
  chats here (off by default).
- An agent sees the paired computers: online or not, OS, CPU, memory,
  installed providers, how busy, and whether they have this project.
- An agent starts a chat on a named computer, or lets sai-rs pick one from
  needs (OS, provider, effort, memory).
- The remote chat runs in its own chat worktree of that machine's clone of
  the same repository (matched by git remote), so it never touches the
  owner's checkout.
- The agent reads progress, sends follow-ups, stops it, and fetches the
  result as a patch it can apply here.
- A machine without a clone clones the project itself and its agent sets
  it up first (added 2026-12-24 at the user's request; see Cloning).

## Non-goals

- Remote approvals answered by the asking agent. Approvals stay on the
  target (its desktop or a paired phone), as the link spec says.
- A scheduler that splits a task by itself. The agent decides the pieces;
  sai-rs picks machines and runs them.
- Opening a remote workspace in a window (phase 3).

## Pairing

Settings › Devices gets **Pair a computer**: type the 9-digit code the other
computer shows under **Pair a device**, check the matching words, and the
other owner clicks Allow. It uses `pair_with_code` with this machine's link
identity and link folder, kind `desktop`.

Both machines keep pairings in the same `pairings.json` their link server
reads, so the pairing is mutual for free: each side stores the other's key,
which both lets it connect in and names a desktop it can dial
(`DesktopId(public)`, default relay, LAN by mDNS). Pairing a computer turns
link on here, and the server reloads its pairings.

Each `desktop` pairing in the list gets a toggle: **Its agents may start
chats here** (`may_start_agent_chats`).

## Wire (feature `agents`)

- `peer.info` → `{name, os, arch, cpus, memory_mb, providers, busy,
  accepts_agents, projects: [{root, name, repo}]}`. `repo` is the normalized
  origin URL (`host/owner/repo`, lowercase, no scheme/user/`.git`).
  `accepts_agents` is this peer's permission here.
- `agent.start {repo?, name?, provider?, prompt, model?, effort?,
  approval_mode?}` → `{chat_id, project, branch?}`. Refused unless the peer
  is a desktop allowed to start agent chats. The project is the one whose
  `repo` matches, else whose folder name matches. The chat is labelled
  `<peer> · agent`, gets a chat worktree when the project is a git repo,
  and its approval mode is never looser than this desktop's default.
  `effort` picks a model when `model` isn't given: for Claude low → haiku,
  medium → sonnet, high → opus; other providers use their configured model.
- `agent.read {chat_id, from?}` → `{busy, needs, items, next}`: transcript
  items from index `from`, and what the chat waits on (`approval`,
  `question`, or null).
- `agent.diff {chat_id}` → `{patch, branch, truncated}`: everything the
  chat's worktree changed since it was made, committed or not, untracked
  files included, capped at 4 MiB.
- Existing `chat.send` and `chat.interrupt` drive follow-ups and stops.

## MCP tools (asking side)

- `peer_list` — the paired computers with the `peer.info` facts and
  whether each has the current project.
- `peer_chat_start {prompt, machine?, os?, provider?, effort?, model?,
  min_memory_gb?, approval_mode?}` — without `machine`, picks among online
  computers that accept agents, have the project and match the needs:
  fewest busy chats first; for `effort: high`, most cores and memory first.
- `peer_chat_read {machine, chat_id, wait_s?}` — new transcript text since
  the last read, and whether it's done or waiting; waits up to `wait_s`
  (max 600) for the turn to end.
- `peer_chat_send {machine, chat_id, message}`, `peer_chat_stop`.
- `peer_diff {machine, chat_id}` — the patch, to `git apply` here.

These block, so the app runs them on their own thread and never on the UI
thread. Connections to paired computers are kept open and reused.

## Cloning

When `agent.start` names a repository the target doesn't have, the asking
side sends its own `origin` URL (`clone_url`; https or ssh only) and the
target clones it with its own git credentials into `link.clone_dir`
(Settings › Devices › Clone folder, default `~/sai-projects`), as the repo
name, reusing an existing clone of the same repo there. Nothing prompts:
a private repo the target can't reach fails with git's message. The fresh
clone joins the target's recent projects, so later jobs find it.

The chat's first message then starts with a note asking its agent to set
the project up (toolchains, dependencies, a first build, per its README
and CI config) before the task. Setup is the agent's job, not a fixed
script: projects differ too much, and the agent can read them. It runs
under the target's approval mode like everything else.

Because cloning (and a big repo's worktree) can outlast a request,
`agent.start` answers with the chat id first and prepares in the
background; `agent.read` reports `preparing` (`peer_chat_read` says
PREPARING) or the `error`. The picker accepts machines that would clone,
behind ones that already have the project. AGENTS ON covers cloning too
(my call: it only ever writes inside the clone folder).

## Peers as subagents

Added 2026-12-24 at the user's request ("other sai-rs instances linked can
almost act like sub agents", option A of three): peer chats behave like a
background subagent does for the asking agent.

- `peer_chat_start` returns at once. A watcher here follows the peer chat
  (`swarm/watch.rs`, kept in `<link dir>/peer-watches.json` across
  restarts). When its turn ends, the asking chat gets a message (queued if
  it's mid-turn, else sent, which starts a turn) with the peer's final
  reply, errors, and where its commits went; when it waits on an approval
  or question, a message says so (its owner answers there). The same for
  `peer_chat_send`. `peer_chat_stop` ends the watch.
- Code goes both ways as git bundles over the link, never through the
  remote: the job carries the asking side's base commit (HEAD, or `base`,
  e.g. a peer branch to review) plus whatever its origin lacks; the result
  comes back as real commits (leftovers committed on the peer first) in the
  local branch `peer/<machine>/<chat id prefix>`. Uncommitted changes here
  don't go; the tool result says so.
- The bridge URL names the chat (`/mcp/<window>/<chat>`), so a tool call
  knows which chat to answer later.

### In the UI

A running job has a row above the asking chat's composer, in the strip
background tasks use (`swarm/jobs.rs`, `PeerRows` in `chat_view/footer.rs`):

```
VENUS       Run the Linux tests       Running cargo test…   4m  ✕
TITAN       Check the installer       Needs approval there  9m  ✕
BACKGROUND  npm run dev                                  shell
```

- The watcher's 5-second poll feeds them, kept apart from the agent's own
  background tasks (it replaces that list whole).
- States: starting, preparing, what the agent is doing, needs an approval or
  answer (red; still given on that computer or a phone), can't reach it.
- ✕ stops the job after a confirm and tells the asking chat. If the computer
  is out of reach it only stops waiting, and says so.
- Clicking a row opens the job's transcript in a read-only tab.
- The row goes when the result message arrives, and comes back after a
  restart with the watch.
- A chat waiting on a job counts as working in the background, in the chat
  list and the workspace squares.
- Chosen over a separate "Computers" panel, which you'd have to go look at.
- Not included: these rows in the phone app; approving a job's requests here.

## Testing

- `sai-link`-level tests: a desktop pairs with another as `desktop` and both
  stores hold each other.
- App tests (headless): `peer.info`, `agent.start` refused without
  permission and accepted with it, approval capped, `agent.read`,
  `agent.diff` against a real temp repo.
- Swarm picker unit tests: machine choice from needs.

## Restarts (added 2026-12-26)

- **The asking computer** keeps its watches on disk and picks them up again.
- **The working computer** resumes the chat (`resume.rs`). Until it works
  again `agent.read` says `preparing`, so it isn't taken for finished. If it
  won't resume (turned off, project gone), `interrupted` is set and the asking
  chat hears the job was cut off.
- A job still being set up is kept in `<link dir>/agent-starts/` and starts
  over under the same chat id, at most 3 times. A clone goes to a temporary
  folder first, so half of one is never used.
- The approval mode and model a job came with are in its chat's log header.
