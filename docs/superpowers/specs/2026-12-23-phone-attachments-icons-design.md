# Phone: attachments, real icons, collapsible drawer

## Why

darkharasho can't send screenshots or photos from the phone app, couldn't
share a screenshot of a layout problem, and wants the app's ASCII glyphs
replaced by real icons. On the small cover screen the slide-out drawer's
sections crowd the list he actually wants (chats, files).

## 1. Attachments

**What the desktop already does.** `crates/chat/src/attachments.rs`: an
attachment is a file saved in `attachments::dir()`; the message carries
marker lines `[Attached image: /abs/path]` / `[Attached file: /abs/path]`
(`compose` / `split`); providers that take images also get them as image
input. `save_pasted(bytes, ext)` stores pasted bytes; `prepare_image` converts
or limits images (`MAX_IMAGE_SIDE` 2000 px, `MAX_IMAGE_BYTES` 3 750 000).

**Desktop.**
- New op `chat.upload {name, kind: "image"|"file", data}` (`data` base64).
  The desktop saves via `save_pasted` (images go through `prepare_image`,
  which also converts HEIC and other convertible formats) and replies
  `{path, kind, name}`. Limits: images up to 15 MB raw before preparation,
  files up to 25 MB; larger → error "too large". Names are sanitised; the
  stored path is always inside `attachments::dir()`.
- New op `chat.attachment {path}` returns `{name, kind, data}` (base64) for a
  path inside `attachments::dir()` only (anything else → "outside
  attachments"), so the phone can show thumbnails from earlier messages.
- Feature string `attachments` in the desktop hello. Doc + fixtures in the
  same commit.

**Phone.**
- Composer gets an attach button (paperclip). It opens a small sheet: Photo
  library (multi-select), Camera, Paste (only when the clipboard has an image),
  Files (any file from the Files app).
- Images are downscaled on the phone to 2000 px longest side and re-encoded
  (JPEG, quality ~85; keep PNG for screenshots with transparency) to stay
  under 3.75 MB before upload.
- Pending attachments show as chips above the field: a thumbnail for images,
  an icon + name for files, × to remove. Upload starts as soon as one is
  added, with progress; a failed upload shows retry on the chip. Send waits
  for uploads to finish (Send disabled with a spinner meanwhile).
- On send the phone composes the marker lines exactly like `compose` (port it
  to Dart against the Rust tests' cases) and sends the text with `chat.send` /
  `chat.queue` as today, so the outbox reconciliation still matches.
- In the transcript, YOU messages split their markers (port of `split`):
  images show as thumbnails (from local bytes if this phone sent them, else
  loaded via `chat.attachment` on demand and cached in memory), files as
  chips. Tapping an image opens it full screen.
- The attach button is hidden when the desktop lacks `attachments`.
- iOS permissions: photo library (picker needs no full access), camera
  (`NSCameraUsageDescription` exists; update the text to cover photos), and
  the document picker. Native plugins mean a TestFlight build.

## 2. Real icons

Use **Lucide** (ISC licence) as an icon font. Icons are 16–18 pt, stroke
style, coloured from theme tokens (muted; amber when active; red for stop).

| Was | Icon |
|---|---|
| ☰ / ‹ / › | `menu` / `chevron-left` / `chevron-right` |
| ↑ send / ■ stop / × | `arrow-up` / `square` / `x` |
| `[ ]` / `[x]` canvas tasks | `square` / `square-check` |
| tool rows | by tool: `terminal` (Bash), `file-text` (Read), `pencil` (Edit/Write), `search` (Grep/Glob/search), `globe` (web), `wrench` (other); status keeps the coloured dot |
| thinking | `brain` |
| file tree | `folder` / `folder-open` / `file` |
| attachments | `paperclip`, `image`, `camera`, `clipboard`, `file` |

Unchanged: the working spinner glyphs (`· ✢ ✳ ✶ ✻ ✽`, matches the desktop)
and the uppercase mono labels. Find every remaining ASCII/Unicode glyph used
as an icon in `mobile/lib` and replace it; keep text that is text.

## 3. Collapsible drawer sections

Every section header in the slide-out drawer (and the medium list pane where
the same sections appear) toggles collapsed/expanded with a chevron. The
collapsed state persists per section across launches
(`shared_preferences` or the existing store). Defaults: PROJECTS collapsed
once a project is open, CHATS and FILES expanded. A collapsed header shows a
count (e.g. `PROJECTS 4`).

## Approaches considered

- **Upload op + desktop's marker lines (chosen):** reuses everything the
  desktop already does; no change to chat logs or providers.
- Sending images inline in the message JSON: would need provider and log
  changes; rejected.
- Icons: Lucide (chosen, thin strokes like Zed) vs Phosphor (rounder). The
  owner approved Lucide.

## Left to the builder

Exact icon sizes per place within 16–18 pt; chip layout; upload progress
visuals; which picker plugins (prefer well-maintained ones already used by
FamChat where possible).
