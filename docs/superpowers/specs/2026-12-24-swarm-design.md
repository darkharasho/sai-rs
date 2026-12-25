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

## Non-goals

- Copying the repository to a machine that has no clone. The target needs
  the project already (it's listed as missing otherwise).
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

## Testing

- `sai-link`-level tests: a desktop pairs with another as `desktop` and both
  stores hold each other.
- App tests (headless): `peer.info`, `agent.start` refused without
  permission and accepted with it, approval capped, `agent.read`,
  `agent.diff` against a real temp repo.
- Swarm picker unit tests: machine choice from needs.
