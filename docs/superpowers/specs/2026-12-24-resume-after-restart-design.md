# Resume chats after a restart

## Why

Restarting sai-rs (to update, or after a crash) stopped every running chat.
Their history stayed, but nothing carried on until darkharasho sent each
one another message. With swarm work running across machines, a restart
here shouldn't strand work. Asked for on 2026-12-24; the calls below are
mine.

## What

- `<data>/resume.json` always lists the chats whose agent is working
  (`ChatCore::live`) and has a log, with their queued and injected messages.
  It's rewritten when a chat starts or stops working or its queue changes,
  so it's right however sai-rs ends: quit, update restart, crash, shutdown.
- Quitting (the quit action, the update restart, closing the last window)
  freezes it first, so the teardown that stops every agent doesn't empty it.
- On the next start, after windows have had a moment to open, each listed
  chat is opened from its log and sent a note: sai-rs restarted mid-turn,
  check what was already done, then finish. The provider session resumes,
  so the agent keeps its context and its worktree. Queued messages follow.
- A resumed chat is held until its work is over (like a chat a paired
  device started), so it runs whether or not a window shows it; the chat
  list shows it working.
- The quit dialog says running chats will pause and pick up where they
  left off, instead of "will be stopped".
- `chat.resume_after_restart` (on by default; Settings › Chat) turns it
  off; off also clears the journal.
- Swarm: how far each remote chat was read is kept in
  `<link dir>/peer-cursors.json` (newest 200), so a resumed asking chat
  reads on from where it was. Reads also re-read the last item while it can
  still change (a reply streaming, a tool running), and recover when a
  remote chat reloaded from its log has fewer items than were read.

## Not done

- Approvals that were open when sai-rs ended aren't restored; the agent
  asks again when it retries.
- Chats that were only running background work get the same note.
