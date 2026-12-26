# Chat menu, archive, and opening files

## Chat menu

Right-clicking a chat in the list: Open, Rename…, Stop (while it works),
Copy Chat ID, Show Log File, Archive / Unarchive, Delete…

## Archive

- Archived chats sit in a dimmer, collapsible list at the bottom of the chat
  list, and are left out of paired phones' lists. The log doesn't change: a
  `<chat id>.archive` file beside it holds the mark (`crates/chat/src/archive.rs`).
- `chat.auto_archive_days` (0 = never, the default) also archives chats
  untouched for that long. It's worked out when the list is drawn, so changing
  the setting takes effect at once. Unarchiving counts as activity.
- A message to an archived chat takes it out. A working chat is never hidden.

## Delete

- Asks first, saying what stops and what stays. The chat's files move to
  `chats/deleted/<chat id>/` for 30 days ("Restore deleted chat" in the command
  palette), then go. Chosen over the system trash: the `trash` crate is
  abandoned, and can't offer Put Back on macOS.
- A worktree with no work of its own goes with the chat; one with unmerged
  changes or unsaved editor tabs stays, with its branch.

## Files

- File references in chats open in the editor: code spans, links, and paths in
  plain text (`src/a.rs:12`, ranges too). Looked for in the chat's folder, the
  project, files its agent touched, then by the path's end through the
  project; several matches ask, none says so (`file_refs.rs`).
- A tool card's file name opens it.
- Agents get an `open_file` tool. It leaves the keyboard in the composer.
- Clients list MCP tools by name only until they're looked up, so agents rarely
  used canvases. `EDITOR_HINT` tells them about canvases and `open_file`.

## Renamed folders

A project folder renamed with a link left at its old name is one project:
recent projects list it once, and chats saved under either name show in it.
